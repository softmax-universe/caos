# Included by `rocaos_disk.nim`: the writer's side of the sealed-segment `.ridx` indexes.
#
# A reader sees the sealed segments through their mapped `.ridx` and state bits, and everything
# else (the "overlay": the active segment and objects without a slab record) as a copy.

proc ridxNoteRecord(ds: RoCaosDiskStore, segId: uint32, oid: Digest256) =
  ## A record of `oid` now lives in `segId`, which is not indexed yet.
  if segId == ds.activeSegId:
    ds.activeOids.add(oid)
  else:
    ds.unsealedOids.mgetOrPut(segId, @[]).add(oid)

proc ridxNoteSealed(ds: RoCaosDiskStore, segId: uint32) =
  ds.unsealedOids[segId] = move(ds.activeOids)
  ds.activeOids = @[]

proc ridxNoteLoose(ds: RoCaosDiskStore, oid: Digest256) =
  ## `oid` may be readable through cells or a recipe rather than a slab record.
  ds.looseOids.incl(oid)

proc lifecycleStamp(ds: RoCaosDiskStore): array[3, int] =
  ## Every live / tombstoned / reclaimed transition moves one of these counters.
  let s = ds.store.stats
  [s.tombstonedObjects, s.revivedObjects, s.reclaimedObjects]

proc sealedSegment(ds: RoCaosDiskStore, segId: uint32, file: RidxFile): SealedSegment =
  newSealedSegment(segId, file, proc(e: RidxEntry): uint8 =
    ds.packObjectLocs.withValue(e.key, meta):
      if meta.segId == segId and meta.offset == e.offset:
        ds.store.gitObjects256.withValue(e.key, grec):
          case grec.lifecycle
          of olcLive: return RidxLive
          of olcTombstoned: return RidxTombstoned
          of olcReclaimed: return RidxRecordOnly
        return RidxRecordOnly
    RidxStale)

proc ridxRefreshStates(ds: RoCaosDiskStore) =
  ## New state bits after GC or revival; open readers keep the ones they hold.
  let stamp = ds.lifecycleStamp
  if stamp == ds.ridxStamp:
    return
  for segId, sealed in ds.ridxSealed.mpairs:
    sealed = ds.sealedSegment(segId, sealed.file)
  ds.ridxStamp = stamp

proc ridxNoteHandleBlob(ds: RoCaosDiskStore, oid: Digest256) =
  ## After a handle write: the blob needs no overlay copy if a plain slab record already
  ## describes it, either not indexed yet or indexed as live.
  ds.packObjectLocs.withValue(oid, meta):
    var inCells = false
    ds.store.packBlobs.withValue(oid, brec):
      inCells = brec.storedInCellSlabs
    if not inCells:
      ds.ridxRefreshStates()
      let sealed = ds.ridxSealed.getOrDefault(meta.segId)
      if sealed == nil: return
      let i = sealed.file.find(oid)
      if i >= 0 and sealed.state(i) == RidxLive: return
  ds.looseOids.incl(oid)

proc ridxEntryFor(oid: Digest256, meta: PackRecordMeta): RidxEntry =
  RidxEntry(key: oid, offset: meta.offset, storedLen: uint32(meta.recBytes),
            rawLen: uint32(meta.uncompressedLen), kind: meta.rpkKind, baseKey: meta.baseOid)

proc ridxBuild(ds: RoCaosDiskStore, segId: uint32, oids: openArray[Digest256]): bool =
  ## Writes and maps the index of one sealed segment. A failure leaves the segment in the
  ## overlay: the index is only a derived copy.
  var entries: seq[RidxEntry]
  var seen = initHashSet[Digest256]()
  for oid in oids:
    ds.packObjectLocs.withValue(oid, meta):
      if meta.segId == segId and not seen.containsOrIncl(oid):
        entries.add(ridxEntryFor(oid, meta[]))
  try:
    writeRidx(ds.dir, segId, entries)
  except OSError:
    return false
  let file = openRidx(ridxPath(ds.dir, segId), segId)
  if file == nil:
    return false
  ds.ridxSealed[segId] = ds.sealedSegment(segId, file)
  inc ds.ridxFilesWritten
  true

proc ridxSealPending(ds: RoCaosDiskStore) =
  ## Indexes the segments sealed since the last call. Not during a compaction, whose copied
  ## records get their new location only after the WAL commit.
  if ds.ridxHold or ds.unsealedOids.len == 0:
    return
  ds.ridxRefreshStates()
  var ids = toSeq(ds.unsealedOids.keys)
  ids.sort()
  for segId in ids:
    if segId notin ds.segments or ds.segments[segId].unlinked or
       ds.ridxBuild(segId, ds.unsealedOids[segId]):
      ds.unsealedOids.del(segId)

proc ridxDrop(ds: RoCaosDiskStore, segId: uint32) =
  ## The segment is being unlinked. Readers keep their mapping.
  ds.ridxSealed.del(segId)
  ds.unsealedOids.del(segId)
  discard unlinkIdempotent(ridxPath(ds.dir, segId))

proc ridxAfterGc(ds: RoCaosDiskStore) =
  var gone: seq[Digest256]
  for oid in ds.looseOids:
    ds.store.gitObjects256.withValue(oid, grec):
      if grec.lifecycle == olcReclaimed: gone.add(oid)
    do:
      if oid notin ds.store.packBlobs: gone.add(oid)
  for oid in gone: ds.looseOids.excl(oid)
  ds.ridxRefreshStates()

proc ridxAttach(ds: RoCaosDiskStore) =
  ## End of a successful open: maps the sealed indexes, rebuilding any that is missing (older
  ## store), damaged or behind the recovered index, and removes the ones without a segment.
  var bySeg = initTable[uint32, seq[Digest256]]()
  for oid, meta in ds.packObjectLocs:
    bySeg.mgetOrPut(meta.segId, @[]).add(oid)
    if meta.segId == ds.activeSegId:
      ds.activeOids.add(oid)
  for oid in ds.store.gitObjects256.keys:
    if oid notin ds.packObjectLocs:
      ds.looseOids.incl(oid)
  for oid, brec in ds.store.packBlobs:
    if brec.storedInCellSlabs or oid notin ds.packObjectLocs:
      ds.looseOids.incl(oid)
  ds.ridxStamp = ds.lifecycleStamp

  var wanted = initHashSet[string]()
  for segId, seg in ds.segments:
    if not seg.sealed or seg.unlinked:
      continue
    wanted.incl(ridxFileName(segId))
    let path = ridxPath(ds.dir, segId)
    var file = openRidx(path, segId)
    if file != nil:
      for oid in bySeg.getOrDefault(segId):
        let i = file.find(oid)
        if i < 0 or file.entry(i) != ridxEntryFor(oid, ds.packObjectLocs[oid]):
          file = nil
          break
    if file != nil:
      ds.ridxSealed[segId] = ds.sealedSegment(segId, file)
    else:
      if fileExists(path): inc ds.ridxFilesRejected
      discard ds.ridxBuild(segId, bySeg.getOrDefault(segId))
      if segId notin ds.ridxSealed:
        ds.unsealedOids[segId] = bySeg.getOrDefault(segId)

  for kind, path in walkDir(ds.dir):
    let name = extractFilename(path)
    if kind == pcFile and name.startsWith(RidxPrefix) and
       (name.endsWith(RidxTmpSuffix) or (name.endsWith(".ridx") and name notin wanted)):
      discard unlinkIdempotent(path)

proc sealedIndexView*(ds: RoCaosDiskStore): tuple[sealed: seq[SealedSegment],
                                                  overlay: seq[Digest256]] =
  ## What a snapshot reader needs, at a cost linear in the segments and the overlay only (plus
  ## one pass over the sealed entries after a GC or revival). `sealed` is newest first.
  ds.ridxSealPending()
  ds.ridxRefreshStates()
  var ids = toSeq(ds.ridxSealed.keys)
  ids.sort(order = Descending)
  for segId in ids:
    result.sealed.add(ds.ridxSealed[segId])
  result.overlay = ds.activeOids
  for oids in ds.unsealedOids.values:
    result.overlay.add(oids)
  for oid in ds.looseOids:
    result.overlay.add(oid)

proc ridxStats*(ds: RoCaosDiskStore): tuple[mapped, written, rejected, overlay: int] =
  ## `rejected`: files found at open that were damaged or stale, and were rebuilt.
  var overlay = ds.activeOids.len + ds.looseOids.len
  for oids in ds.unsealedOids.values: overlay += oids.len
  (ds.ridxSealed.len, ds.ridxFilesWritten, ds.ridxFilesRejected, overlay)

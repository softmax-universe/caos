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
  ## The state of a cold entry comes from the cold tier alone, so that open and refresh cost
  ## one pass over the entries and a hot-table lookup only for the rest.
  let cold = if ds.cold == nil: nil else: ds.cold.coldSegment(segId)
  var states = newSeq[uint8]((file.len + 3) div 4)
  for i in 0 ..< file.len:
    var state = RidxStale
    if cold != nil and (cold.mask[i] and (1'u8 shl ColdGit)) != 0:
      state = if ds.cold.classes[cold.classOf[i]].lifecycle == uint8(ord(olcLive)): RidxLive
              else: RidxTombstoned
    else:
      let e = file.entry(i)
      ds.packObjectLocs.withValue(e.key, meta):
        if meta.segId == segId and meta.offset == e.offset:
          state = RidxRecordOnly
          if e.key in ds.store.gitObjects256:
            case ds.store.gitObjects256.peek(e.key).lifecycle
            of olcLive: state = RidxLive
            of olcTombstoned: state = RidxTombstoned
            of olcReclaimed: discard
    states[i shr 2] = states[i shr 2] or (state shl (2 * (i and 3)))
  newSealedSegment(segId, file, states)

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

proc ridxBuild(ds: RoCaosDiskStore, segId: uint32): bool =
  ## Writes and maps the index of one sealed segment. A failure leaves the segment in the
  ## overlay and its records in the hot tables.
  var entries: seq[RidxEntry]
  if not slabEntries(packSegmentPath(ds.dir, segId), ds.segments[segId].committedBytes, entries):
    return false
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

proc slabRecordsIntact(ds: RoCaosDiskStore, segId: uint32): bool =
  ## Every committed record of a sealed slab is framed and carries its own tag.
  let committed = ds.segments[segId].committedBytes
  var map: MemFile
  try:
    map = memfiles.open(packSegmentPath(ds.dir, segId), fmRead)
  except OSError:
    return committed == 0'u64
  defer: map.close()
  if uint64(map.size) < committed: return false
  let data = cast[ptr UncheckedArray[byte]](map.mem)
  var at = 0'u64
  while at < committed:
    if at + uint64(PackMinRecordBytes) > committed: return false
    let head = int(at)
    let total = uint64(PackMinRecordBytes) +
      uint64(readPackLen(data.toOpenArray(head, head + PackHeaderBytes - 1), 9))
    if at + total > committed: return false
    var kind: uint8
    var payload: seq[byte]
    if not verifyPackRecordBytes(data.toOpenArray(head, head + int(total) - 1),
                                 default(Digest256), kind, payload):
      return false
    at += total
  true

proc ridxSealPending(ds: RoCaosDiskStore) =
  ## Indexes the segments sealed since the last call. Not during a compaction, whose copied
  ## records get their new location only after the WAL commit.
  if ds.ridxHold or ds.unsealedOids.len == 0:
    return
  ds.faultAt(fpRidxSeal)
  ds.ridxRefreshStates()
  var ids = toSeq(ds.unsealedOids.keys)
  ids.sort()
  for segId in ids:
    if segId in ds.damagedSlabs: continue
    if segId notin ds.segments or ds.segments[segId].unlinked or
       ds.ridxBuild(segId):
      ds.unsealedOids.del(segId)
  ds.evictCold()

proc ridxDrop(ds: RoCaosDiskStore, segId: uint32) =
  ## The segment is being unlinked. Readers keep their mapping.
  ds.thawSegment(segId)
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
  ## store), damaged or behind the recovered index, removes the ones without a segment, and
  ## moves the clean sealed objects to the cold tier.
  var bySeg = initTable[uint32, seq[Digest256]]()
  for oid, meta in ds.packObjectLocs.hot:
    bySeg.mgetOrPut(meta.segId, @[]).add(oid)
    if meta.segId == ds.activeSegId:
      ds.activeOids.add(oid)
  for oid in ds.store.gitObjects256.hot.keys:
    if oid notin ds.packObjectLocs:
      ds.looseOids.incl(oid)
  for oid, brec in ds.store.packBlobs.hot:
    if brec.storedInCellSlabs or oid notin ds.packObjectLocs:
      ds.looseOids.incl(oid)
  ds.ridxStamp = ds.lifecycleStamp

  var wanted = initHashSet[string]()
  for segId, seg in ds.segments:
    if not seg.sealed or seg.unlinked:
      continue
    wanted.incl(ridxFileName(segId))
    let path = ridxPath(ds.dir, segId)
    let cold = ds.cold.coldSegment(segId)
    var file: RidxFile
    var entries: seq[RidxEntry]
    var sound = false
    if cold != nil: ## `index.snap` vouches for the image
      file = openRidxChecked(path, segId, cold.file.checksum)
      sound = file != nil
    else:
      # An index must equal what its slab gives, or it could not be rebuilt for a later
      # `index.snap`. Earlier builds left superseded records out.
      file = openRidx(path, segId)
      if file != nil and
         slabEntries(packSegmentPath(ds.dir, segId), seg.committedBytes, entries):
        let canon = memoryRidx(segId, entries)
        sound = canon != nil and canon.checksum == file.checksum
    if sound:
      ds.ridxSealed[segId] = ds.sealedSegment(segId, file)
      if cold != nil: cold.file = file
    elif cold == nil and not ds.slabRecordsIntact(segId):
      # An index rebuilt from damaged headers would name the wrong records and replace the
      # evidence of which ones were there. Keep what is on disk and write nothing; reads of
      # the damaged record fail their tag. (A cold segment's headers are vouched for by the
      # checksum in `index.snap`.)
      ds.damagedSlabs.incl(segId)
      if file == nil and fileExists(path): inc ds.ridxFilesRejected
      ds.unsealedOids[segId] = bySeg.getOrDefault(segId)
    else:
      if file == nil and fileExists(path): inc ds.ridxFilesRejected
      if ds.readOnly:
        checkDiskInvariant(cold == nil, "Missing or stale .ridx of a cold segment " & $segId)
        ds.unsealedOids[segId] = bySeg.getOrDefault(segId)
      elif not ds.ridxBuild(segId):
        ds.unsealedOids[segId] = bySeg.getOrDefault(segId)
      elif cold != nil:
        cold.file = ds.ridxSealed[segId].file

  for kind, path in walkDir(ds.dir):
    let name = extractFilename(path)
    if not ds.readOnly and kind == pcFile and name.startsWith(RidxPrefix) and
       (name.endsWith(RidxTmpSuffix) or (name.endsWith(".ridx") and name notin wanted)):
      discard unlinkIdempotent(path)
  ds.evictCold()

proc sealedIndexView*(ds: RoCaosDiskStore): tuple[sealed: seq[SealedSegment],
                                                  overlay: seq[Digest256]] =
  ## What a snapshot reader needs, at a cost linear in the segments and the overlay only (plus
  ## one pass over the sealed entries after a GC or revival). `sealed` is newest first.
  ds.checkNotPoisoned()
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

proc hotIndexEntries*(ds: RoCaosDiskStore): tuple[hot, cold: int] =
  ## Records of the physical record table held in memory, and only in sealed `.ridx` files.
  (ds.packObjectLocs.hot.len, ds.packObjectLocs.len - ds.packObjectLocs.hot.len)

## Snapshot-pinned concurrent readers over `pack_delta.<seg>.slab` and `cells.slab`.
##
## `openSnapshotReader` runs under the writer's serialization: it makes pending bytes durable,
## shares the sealed segments' mapped `.ridx` indexes, copies only the overlay (active segment,
## cell-backed blobs, tree recipes) and `dup`s the file descriptors. Afterwards the reader
## never touches the store again, so any number of threads may call `headObject` / `readObject`
## while the writer appends, rolls segments, runs GC and compacts. Slab bytes are append-only and
## an unlinked segment stays readable through its `dup`ed descriptor.
##
## Everything reachable from a `RoCaosSnapshotReader` is immutable after open, except the atomic
## touch flags. Build with `--threads:on --mm:atomicArc -d:useMalloc` to share it across threads.

import std/[algorithm, os, posix, sets, strutils, tables]
import ./[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk, rocaos_scrub]
export rocaos_scrub

type
  ReaderSource = enum
    rsMissingBytes ## Indexed, but with no readable representation: reads report corruption
    rsPack         ## Framed `RPK1` record at `(segId, offset)`
    rsBytes        ## Tree recipe or memory-only body, copied at open

  ReaderObject = object
    kind: GitObjectKind
    lifecycle: ObjectLifecycle
    source: ReaderSource
    segId: uint32
    offset: uint64
    body: seq[byte]
    touched: bool ## Set by any reader thread (atomic store), drained by the writer

  CellCarrier = object
    onDisk: bool
    startIdx: uint64
    count: int
    cells: seq[RoCaosCell] ## Only when the span has no disk location

  CellBlob = object
    isDelta: bool
    baseOid: Digest256
    uncompressedLen: int
    carriers: seq[CellCarrier]

  SealedView = object
    index: SealedSegment          ## Shared with the writer and other readers; immutable
    touched: ptr UncheckedArray[bool] ## Per entry, atomic

  RoCaosSnapshotReader* = ref object
    sealed: seq[SealedView] ## Newest segment first
    objects: Table[Digest256, ReaderObject]
    packLocs: Table[Digest256, PackRecordMeta]
    cellBlobs: Table[Digest256, CellBlob]
    segFds: Table[uint32, cint]
    ridxFds: Table[uint32, cint] ## `.ridx` of sealed segments without a mapped index, for `scrub`
    refs: Table[string, Digest256] ## SHA-1 refs under `Sha1RefPrefix`
    gcRoots: seq[Digest256] ## Blobs and objects that handles and workspaces keep live
    horizon: int
    shallow: bool
    tailFrames: int ## WAL frames since `index.snap`
    snapshotDamaged: bool ## A lock-free open found `index.snap` unusable
    tornTail*: bool ## A lock-free open left uncommitted bytes out (or a writer was appending)
    cellsFd: cint
    dir: string
    extents: seq[tuple[segId: uint32, bytes: uint64, sealed: bool]] ## Ascending, for `scrub`
    cellsEnd: uint64
    cellExpect: Table[uint64, CanonicalC32]
    cellRefs: seq[CellRef]

  RecordLoc = tuple[found: bool, segId: uint32, offset: uint64, recBytes: int, kind: uint8]

var F_DUPFD_CLOEXEC {.importc, header: "<fcntl.h>".}: cint

proc dupFd(fd: cint): cint =
  result = posix.fcntl(fd, F_DUPFD_CLOEXEC, cint(0))
  if result < 0:
    raise newException(IOError, "cannot duplicate a slab descriptor for a reader")

proc close*(r: RoCaosSnapshotReader) =
  for view in r.sealed:
    if view.touched != nil:
      deallocShared(view.touched)
  r.sealed.setLen(0)
  for fd in r.segFds.values:
    discard posix.close(fd)
  r.segFds.clear()
  for fd in r.ridxFds.values:
    discard posix.close(fd)
  r.ridxFds.clear()
  if r.cellsFd >= 0:
    discard posix.close(r.cellsFd)
    r.cellsFd = -1

proc openSnapshotReader*(ds: RoCaosDiskStore): RoCaosSnapshotReader =
  ## Must be serialized with every other call on `ds`. Cost is linear in the number of segments
  ## and of overlay objects, not of sealed ones. GC sweeps renew the sealed state bits
  ## themselves; the first open after a revival passes once over the sealed entries to do so.
  ds.checkNotPoisoned()
  doAssert ds != nil and ds.isOpen, "RoCaosDiskStore is closed"
  ds.syncOrdered() # every indexed byte is now in its file, and durable
  let view = ds.sealedIndexView()
  result = RoCaosSnapshotReader(cellsFd: -1)
  try:
    for index in view.sealed:
      result.sealed.add(SealedView(index: index, touched:
        cast[ptr UncheckedArray[bool]](allocShared0(max(1, index.file.len)))))
    result.cellsFd = dupFd(ds.cellsFd)
    var mapped = initHashSet[uint32]()
    for index in view.sealed:
      mapped.incl(index.segId)
    for segId, seg in ds.segments:
      if not seg.unlinked and seg.fd >= 0:
        result.segFds[segId] = dupFd(seg.fd)
        result.extents.add((segId, seg.committedBytes, segId != ds.activeSegId))
        if segId != ds.activeSegId and segId notin mapped:
          # A mapped index needs no descriptor: the mapping survives a compaction's unlink.
          # Anything else is opened now, so that compaction cannot take it from `scrub`.
          let ridx = openPinned(ridxPath(ds.dir, segId))
          if ridx >= 0: result.ridxFds[segId] = ridx
    result.extents.sort(proc(a, b: auto): int = cmp(a.segId, b.segId))
    result.dir = ds.dir
    result.refs = ds.gitRefSnapshot()
    result.horizon = ds.store.commitHorizonDepth
    result.shallow = ds.store.historyShallow
    result.tailFrames = ds.walFramesSinceSnapshot
    for _, h in ds.store.handles:
      for _, ent in h.entries:
        if ent.hasGitBlob: result.gcRoots.add(ent.gitBlobOid)
    for _, ws in ds.store.workspaces:
      if ws != nil and ws.state != nil:
        for _, leaf in ws.state.leaves: result.gcRoots.add(leaf.oid)
    for sid in ds.store.collectReachablePinnedMountSnapshots():
      ds.store.pinnedMountSnapshots.withValue(sid, snap):
        for _, leaf in snap[].leaves: result.gcRoots.add(leaf.oid)
    result.cellsEnd = ds.cellsEndCount
    for c, span in ds.canonicalCellSpans:
      result.cellExpect[span.startIdx] = c
      result.cellRefs.add((span.startIdx, uint64(span.count)))
    for c, orec in ds.store.objects: # the other spans `index.snap` and compaction keep
      if orec.lifecycle != olcReclaimed and orec.hasDiskCellSpan and c notin ds.canonicalCellSpans:
        result.cellRefs.add((orec.diskCellStartIdx, uint64(orec.diskCellCount)))

    for oid in view.overlay:
      ds.packObjectLocs.withValue(oid, meta):
        result.packLocs[oid] = meta[]

      ds.store.packBlobs.withValue(oid, rec):
        if rec.lifecycle != olcReclaimed and rec.storedInCellSlabs:
          var blob = CellBlob(isDelta: rec.kind == pskGitDelta,
                              uncompressedLen: rec.uncompressedLen)
          if rec.kind == pskGitDelta:
            blob.baseOid = rec.baseBlobOid
          for cc in rec.carrierCells:
            if cc notin ds.store.objects or ds.store.objects[cc].lifecycle == olcReclaimed:
              continue
            let span = ds.store.objects[cc]
            if span.hasDiskCellSpan:
              blob.carriers.add(CellCarrier(onDisk: true, startIdx: span.diskCellStartIdx,
                                            count: int(span.diskCellCount)))
            elif span.rawCells.len > 0:
              blob.carriers.add(CellCarrier(cells: span.rawCells))
          result.cellBlobs[oid] = blob

      ds.store.gitObjects256.withValue(oid, grec):
        if grec.lifecycle != olcReclaimed:
          var obj = ReaderObject(kind: grec.kind, lifecycle: grec.lifecycle)
          if grec.kind == gokBlob:
            # Blobs resolve through `cellBlobs` first, then the physical record table.
            if oid in result.packLocs:
              obj.source = rsPack
              obj.segId = result.packLocs[oid].segId
              obj.offset = result.packLocs[oid].offset
          elif grec.isTreeRecipe:
            obj.source = rsBytes
            obj.body = serializeTreeRecipe(grec.treeEntries, isSha1Key(oid))
          elif grec.hasDiskLoc:
            obj.source = rsPack
            obj.segId = grec.diskSegId
            obj.offset = grec.diskRecOffset
          elif grec.contentLoaded:
            obj.source = rsBytes
            obj.body = grec.rawContent
          result.objects[oid] = obj
  except CatchableError:
    result.close()
    raise

proc storeDir*(r: RoCaosSnapshotReader): string = r.dir

proc scrub*(r: RoCaosSnapshotReader): ScrubReport =
  ## Verifies every byte that was committed when `r` was opened (`rocaos_scrub.nim`). Like the
  ## reads, it takes no lock and runs while the writer goes on.
  var src = ScrubSource(dir: r.dir, cellsFd: r.cellsFd, cellsEnd: r.cellsEnd,
                        cellExpect: r.cellExpect, cellRefs: r.cellRefs)
  var mapped = initTable[uint32, RidxFile]()
  for view in r.sealed:
    mapped[view.index.segId] = view.index.file
  for e in r.extents:
    var seg = ScrubSegment(segId: e.segId, fd: r.segFds[e.segId], extent: e.bytes,
                           sealed: e.sealed, ridxFd: r.ridxFds.getOrDefault(e.segId, -1))
    if e.segId in mapped:
      seg.ridxPath = ridxPath(r.dir, e.segId)
      seg.ridxMapped = mapped[e.segId]
    src.segments.add(seg)
  runScrub(src, result)
  if r.snapshotDamaged:
    result.findings.add(ScrubFinding(kind: sfSnapshot))

proc storeGeneration(dir: string): tuple[pinned: seq[(string, uint64)], sizes: seq[(string, int64)]] =
  ## `pinned`: what appending never changes. A writer replaces `index.snap` and `cells.slab` by
  ## rename and unlinks segments only when it reclaims space. `sizes` shows that it wrote at all.
  try:
    for kind, path in walkDir(dir):
      let name = extractFilename(path)
      var st: Stat
      if posix.stat(path.cstring, st) != 0: continue
      if name == "index.snap" or name == "cells.slab" or name.endsWith(".slab") or
         (name.startsWith("handles.") and name.endsWith(".wal")):
        result.pinned.add((name, uint64(st.st_ino)))
        result.sizes.add((name, int64(st.st_size)))
  except OSError:
    discard
  result.pinned.sort()
  result.sizes.sort()

proc openLockFreeReader*(dir: string): RoCaosSnapshotReader =
  ## A snapshot reader of the store in `dir` that takes no lock and writes nothing, so it works
  ## while another process holds `rocaos.lock` and never makes that writer wait. The view is
  ## the committed prefix of the log as found; queued, unflushed writes are not in it. An
  ## attempt that a reclaiming writer overtook is repeated.
  const Attempts = 200
  for attempt in 1 .. Attempts:
    let before = storeGeneration(dir)
    var ds: RoCaosDiskStore
    try:
      ds = openRoCaosDiskStore(dir, readOnly = true)
      result = openSnapshotReader(ds)
      result.tornTail = ds.lastRecovery.hadTruncation
      result.snapshotDamaged = ds.lastRecovery.snapshotFallbackUsed
      ds.close()
      let after = storeGeneration(dir)
      var replaced = false
      for entry in before.pinned:
        if entry notin after.pinned: replaced = true
      if not replaced or attempt == Attempts:
        return
      result.close()
    except CatchableError:
      if ds != nil: ds.close()
      # Nothing changed meanwhile: the failure is the store's, not a race.
      if attempt == Attempts or storeGeneration(dir) == before:
        raise
    sleep(min(attempt, 20))

proc findSealed(r: RoCaosSnapshotReader, oid: Digest256,
                states: set[uint8]): tuple[view, entry: int] =
  ## The newest sealed record of `oid` that is in one of `states`.
  for v in 0 ..< r.sealed.len:
    let i = r.sealed[v].index.file.find(oid)
    if i >= 0 and r.sealed[v].index.state(i) in states:
      return (v, i)
  (-1, -1)

proc findSealedObject(r: RoCaosSnapshotReader, oid: Digest256): tuple[view, entry: int] =
  result = r.findSealed(oid, {RidxRecordOnly, RidxLive, RidxTombstoned})
  if result.view >= 0 and r.sealed[result.view].index.state(result.entry) == RidxRecordOnly:
    return (-1, -1)

proc locate(r: RoCaosSnapshotReader, oid: Digest256): RecordLoc =
  r.packLocs.withValue(oid, meta):
    return (true, meta.segId, meta.offset, meta.recBytes, meta.rpkKind)
  let hit = r.findSealed(oid, {RidxRecordOnly, RidxLive, RidxTombstoned})
  if hit.view >= 0:
    let index = r.sealed[hit.view].index
    let e = index.file.entry(hit.entry)
    return (true, index.segId, e.offset, int(e.storedLen), e.kind)

proc kindOfRecord(rpkKind: uint8): GitObjectKind =
  case fullKindOf(rpkKind)
  of PackKindFullGitTree, PackKindSha1Tree: gokTree
  of PackKindFullGitCommit, PackKindSha1Commit: gokCommit
  else: gokBlob

proc headObject*(r: RoCaosSnapshotReader, oid: Digest256): GitObjectStatus =
  r.objects.withValue(oid, obj):
    atomicStoreN(addr obj.touched, true, ATOMIC_RELAXED)
    return if obj.lifecycle == olcLive: gosLive else: gosTombstonedRecoverable
  let hit = r.findSealedObject(oid)
  if hit.view >= 0:
    atomicStoreN(addr r.sealed[hit.view].touched[hit.entry], true, ATOMIC_RELAXED)
    return if r.sealed[hit.view].index.state(hit.entry) == RidxLive: gosLive
           else: gosTombstonedRecoverable
  gosMissing

iterator touchedOids*(r: RoCaosSnapshotReader): Digest256 =
  ## Ids read since the last drain; clears their flags.
  for oid, obj in r.objects.mpairs:
    if atomicExchangeN(addr obj.touched, false, ATOMIC_RELAXED):
      yield oid
  for view in r.sealed:
    for i in 0 ..< view.index.file.len:
      if atomicExchangeN(addr view.touched[i], false, ATOMIC_RELAXED):
        yield view.index.file.entry(i).key

proc preadInto(fd: cint, offset: uint64, buf: var seq[byte]): bool =
  var got = 0
  while got < buf.len:
    let rc = posix.pread(fd, addr buf[got], buf.len - got, Off(int64(offset) + int64(got)))
    if rc < 0:
      if errno == EINTR: continue
      raise newException(IOError, "reader pread failed: " & $strerror(errno))
    if rc == 0:
      return false # truncated: damage, not an I/O error
    got += rc
  true

proc readContent(r: RoCaosSnapshotReader, oid: Digest256, outBytes: var seq[byte],
                 depth: int): bool

proc readPackRecord(r: RoCaosSnapshotReader, segId: uint32, offset: uint64, oid: Digest256,
                    outBytes: var seq[byte], depth: int, hintRecBytes: int = 0): bool =
  if segId notin r.segFds:
    return false
  let fd = r.segFds[segId]
  var rec: seq[byte]
  var uncompLen, payLen: int
  if hintRecBytes >= PackHeaderBytes + RecordTagBytes:
    rec = newSeq[byte](hintRecBytes)
    if not preadInto(fd, offset, rec):
      return false
    uncompLen = readPackLen(rec, 5)
    payLen = readPackLen(rec, 9)
    if uncompLen > MaxSlabPayloadBytes or payLen > MaxSlabPayloadBytes or
       PackHeaderBytes + payLen + RecordTagBytes != hintRecBytes:
      return false
  else:
    rec = newSeq[byte](PackHeaderBytes)
    if not preadInto(fd, offset, rec):
      return false
    uncompLen = readPackLen(rec, 5)
    payLen = readPackLen(rec, 9)
    if uncompLen > MaxSlabPayloadBytes or payLen > MaxSlabPayloadBytes:
      return false
    rec.setLen(PackHeaderBytes + payLen + RecordTagBytes)
    if not preadInto(fd, offset, rec):
      return false
  var kind: uint8
  var payload, decoded: seq[byte]
  if not verifyPackRecordBytes(rec, oid, kind, payload) or
     not decodePackPayload(kind, uncompLen, payload, decoded):
    return false
  if not isDeltaKind(kind):
    outBytes = decoded
    return true
  var baseOid: Digest256
  for i in 0 ..< 32: baseOid[i] = rec[PackHeaderBytes - 32 + i]
  if isSha1Key(baseOid) != isSha1Key(oid):
    return false
  let baseLoc = r.locate(baseOid)
  if baseLoc.found and fullKindOf(baseLoc.kind) != fullKindOf(kind):
    return false
  var base: seq[byte]
  r.readContent(baseOid, base, depth + 1) and
    applyGitDelta(base, decoded, outBytes, MaxSlabPayloadBytes) and outBytes.len == uncompLen

proc readCellBlob(r: RoCaosSnapshotReader, blob: CellBlob, outBytes: var seq[byte],
                  depth: int): bool =
  for carrier in blob.carriers:
    var cells = carrier.cells
    if carrier.onDisk:
      var raw = newSeq[byte](carrier.count * CellBytes)
      if raw.len == 0 or
         not preadInto(r.cellsFd, carrier.startIdx * uint64(CellBytes), raw):
        continue
      cells = newSeq[RoCaosCell](carrier.count)
      for i in 0 ..< carrier.count:
        for j in 0 ..< CellBytes:
          cells[i][j] = char(raw[i * CellBytes + j])
    let scan = scanAndUnpackCells(cells)
    if scan.commits.len != 1 or not scan.commits[0].commitVerified:
      continue
    if not blob.isDelta:
      outBytes = scan.commits[0].payload
      return true
    var baseOid: Digest256
    var delta, base: seq[byte]
    if decodeGitRefDeltaPayload(scan.commits[0].payload, baseOid, delta) and
       baseOid == blob.baseOid:
      return r.readContent(baseOid, base, depth + 1) and applyGitDelta(base, delta, outBytes) and
        outBytes.len == blob.uncompressedLen
  false

proc readContent(r: RoCaosSnapshotReader, oid: Digest256, outBytes: var seq[byte],
                 depth: int): bool =
  ## Object body of a blob or delta base, following at most `MaxGitDeltaChainDepth` bases.
  if depth > MaxGitDeltaChainDepth:
    return false
  r.cellBlobs.withValue(oid, blob):
    return r.readCellBlob(blob[], outBytes, depth)
  let loc = r.locate(oid)
  if loc.found:
    return r.readPackRecord(loc.segId, loc.offset, oid, outBytes, depth, loc.recBytes)
  r.objects.withValue(oid, obj):
    if obj.source == rsBytes:
      outBytes = obj.body
      return true
  false

proc loadObject(r: RoCaosSnapshotReader, oid: Digest256, outKind: var GitObjectKind,
                outRaw: var seq[byte], touch, anyState: bool): tuple[live, ok: bool] =
  ## `readObject`; `touch = false` leaves no trace, `anyState` also reads tombstoned objects.
  var source: ReaderSource
  var segId: uint32
  var offset: uint64
  var body: seq[byte]
  var recBytes = 0
  r.objects.withValue(oid, obj):
    if obj.lifecycle != olcLive and not anyState:
      return
    if touch: atomicStoreN(addr obj.touched, true, ATOMIC_RELAXED)
    outKind = obj.kind
    source = obj.source
    segId = obj.segId
    offset = obj.offset
    if oid in r.packLocs: recBytes = r.packLocs[oid].recBytes
  do:
    let hit = r.findSealedObject(oid)
    if hit.view < 0 or (r.sealed[hit.view].index.state(hit.entry) != RidxLive and not anyState):
      return
    if touch:
      atomicStoreN(addr r.sealed[hit.view].touched[hit.entry], true, ATOMIC_RELAXED)
    let e = r.sealed[hit.view].index.file.entry(hit.entry)
    outKind = kindOfRecord(e.kind)
    source = rsPack
    segId = r.sealed[hit.view].index.segId
    offset = e.offset
    recBytes = int(e.storedLen)
  result.live = true
  if outKind == gokBlob:
    if not r.readContent(oid, body, 0):
      return
  else:
    case source
    of rsPack:
      if not r.readPackRecord(segId, offset, oid, body, 0, recBytes):
        return
    of rsBytes:
      if not r.readContent(oid, body, 0):
        return
    of rsMissingBytes:
      return
  let (computed, raw) = gitObjectKey(gitKindString(outKind), body, isSha1Key(oid))
  if computed == oid:
    outRaw = raw
    result.ok = true

proc readObject*(r: RoCaosSnapshotReader, oid: Digest256, outKind: var GitObjectKind,
                 outRaw: var seq[byte]): tuple[live, ok: bool] =
  ## `<type> <size>\0<content>` of a live object, verified against `oid`.
  ## `live and not ok` means the stored bytes are damaged.
  r.loadObject(oid, outKind, outRaw, touch = true, anyState = false)

# ---------------------------------------------------------------------------
# Refs as they were at open
# ---------------------------------------------------------------------------

type ReaderRef* = object
  name*: string
  sha1*: bool
  target*: Digest256 ## A SHA-1 id is widened (`narrowOid160`)

proc getRef256*(r: RoCaosSnapshotReader, name: string): tuple[ok: bool, oid256: Digest256] =
  if not validRefName(name) or name notin r.refs:
    return
  (true, r.refs.getOrDefault(name))

proc getRef160*(r: RoCaosSnapshotReader, name: string): tuple[ok: bool, oid160: Digest160] =
  let key = Sha1RefPrefix & name
  if not validRefName(name) or key notin r.refs:
    return
  (true, narrowOid160(r.refs.getOrDefault(key)))

proc listRefs*(r: RoCaosSnapshotReader): seq[ReaderRef] =
  ## Every ref of both namespaces, SHA-1 first, each sorted by name.
  var keys = newSeqOfCap[string](r.refs.len)
  for key in r.refs.keys: keys.add(key)
  keys.sort() # `Sha1RefPrefix` starts with NUL
  for key in keys:
    let sha1 = key.startsWith(Sha1RefPrefix)
    result.add(ReaderRef(name: (if sha1: key[Sha1RefPrefix.len .. ^1] else: key), sha1: sha1,
                         target: r.refs.getOrDefault(key)))

include ./rocaos_reader_doctor

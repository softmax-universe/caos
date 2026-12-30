## Snapshot-pinned concurrent readers over `pack_delta.<seg>.slab` and `cells.slab`.
##
## `openSnapshotReader` runs under the writer's serialization: it makes pending bytes durable,
## copies the object index and `dup`s the file descriptors it refers to. Afterwards the reader
## never touches the store again, so any number of threads may call `headObject` / `readObject`
## while the writer appends, rolls segments, runs GC and compacts. Slab bytes are append-only and
## an unlinked segment stays readable through its `dup`ed descriptor.
##
## Everything reachable from a `RoCaosSnapshotReader` is immutable after open, except the atomic
## touch flags. Build with `--threads:on --mm:atomicArc -d:useMalloc` to share it across threads.

import std/[posix, tables]
import ./[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk]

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

  RoCaosSnapshotReader* = ref object
    objects: Table[Digest256, ReaderObject]
    packLocs: Table[Digest256, PackRecordMeta]
    cellBlobs: Table[Digest256, CellBlob]
    segFds: Table[uint32, cint]
    cellsFd: cint

var F_DUPFD_CLOEXEC {.importc, header: "<fcntl.h>".}: cint

proc dupFd(fd: cint): cint =
  result = posix.fcntl(fd, F_DUPFD_CLOEXEC, cint(0))
  if result < 0:
    raise newException(IOError, "cannot duplicate a slab descriptor for a reader")

proc close*(r: RoCaosSnapshotReader) =
  for fd in r.segFds.values:
    discard posix.close(fd)
  r.segFds.clear()
  if r.cellsFd >= 0:
    discard posix.close(r.cellsFd)
    r.cellsFd = -1

proc openSnapshotReader*(ds: RoCaosDiskStore): RoCaosSnapshotReader =
  ## Must be serialized with every other call on `ds`. Cost is linear in the number of objects.
  doAssert ds != nil and ds.isOpen, "RoCaosDiskStore is closed"
  ds.syncOrdered() # every indexed byte is now in its file, and durable
  result = RoCaosSnapshotReader(cellsFd: -1, packLocs: ds.packObjectLocs)
  try:
    result.cellsFd = dupFd(ds.cellsFd)
    for segId, seg in ds.segments:
      if not seg.unlinked and seg.fd >= 0:
        result.segFds[segId] = dupFd(seg.fd)

    for oid, rec in ds.store.packBlobs:
      if rec.lifecycle == olcReclaimed or not rec.storedInCellSlabs:
        continue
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

    for oid, grec in ds.store.gitObjects256:
      if grec.lifecycle == olcReclaimed:
        continue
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

proc headObject*(r: RoCaosSnapshotReader, oid: Digest256): GitObjectStatus =
  r.objects.withValue(oid, obj):
    atomicStoreN(addr obj.touched, true, ATOMIC_RELAXED)
    return if obj.lifecycle == olcLive: gosLive else: gosTombstonedRecoverable
  gosMissing

iterator touchedOids*(r: RoCaosSnapshotReader): Digest256 =
  ## Ids read since the last drain; clears their flags.
  for oid, obj in r.objects.mpairs:
    if atomicExchangeN(addr obj.touched, false, ATOMIC_RELAXED):
      yield oid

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
  if baseOid in r.packLocs and
     fullKindOf(r.packLocs.getOrDefault(baseOid).rpkKind) != fullKindOf(kind):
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
  r.packLocs.withValue(oid, meta):
    return r.readPackRecord(meta.segId, meta.offset, oid, outBytes, depth, meta.recBytes)
  r.objects.withValue(oid, obj):
    if obj.source == rsBytes:
      outBytes = obj.body
      return true
  false

proc readObject*(r: RoCaosSnapshotReader, oid: Digest256, outKind: var GitObjectKind,
                 outRaw: var seq[byte]): tuple[live, ok: bool] =
  ## `<type> <size>\0<content>` of a live object, verified against `oid`.
  ## `live and not ok` means the stored bytes are damaged.
  var source: ReaderSource
  var segId: uint32
  var offset: uint64
  var body: seq[byte]
  r.objects.withValue(oid, obj):
    if obj.lifecycle != olcLive:
      return
    atomicStoreN(addr obj.touched, true, ATOMIC_RELAXED)
    outKind = obj.kind
    source = obj.source
    segId = obj.segId
    offset = obj.offset
  do:
    return
  result.live = true
  if outKind == gokBlob:
    if not r.readContent(oid, body, 0):
      return
  else:
    case source
    of rsPack:
      let hint = if oid in r.packLocs: r.packLocs[oid].recBytes else: 0
      if not r.readPackRecord(segId, offset, oid, body, 0, hint):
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

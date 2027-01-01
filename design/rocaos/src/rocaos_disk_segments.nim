# Included by `rocaos_disk.nim`: rolling pack segments and append queues.

proc rollPackSegment*(ds: RoCaosDiskStore, emitWalFrame: bool = true): uint32 {.discardable.} =
  ## Seals & `fsync`s the current active `pack_delta.<seg>.slab`, opens
  ## `pack_delta.<activeSegId + 1:06d>.slab`, `fsync`s the parent directory, and records
  ## `walRollPackSegment` so sealed `(segId, offset)` coordinates never move (`P10`).
  ds.checkNotPoisoned()
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  let oldSegId = ds.activeSegId
  var oldSeg = ds.segments[oldSegId]
  if oldSeg.pendingBytes.len > 0:
    writeAllFd(oldSeg.fd, oldSeg.pendingBytes)
    oldSeg.committedBytes += uint64(oldSeg.pendingBytes.len)
    oldSeg.pendingBytes.setLen(0)
    fsyncChecked(oldSeg.fd)
    inc ds.fsyncCountPack
  let sealedBytes = oldSeg.queuedEndOffset
  oldSeg.sealed = true
  ds.segments[oldSegId] = oldSeg

  let newSegId = oldSegId + 1'u32
  let newPath = packSegmentPath(ds.dir, newSegId)
  let newFd = posix.open(newPath.cstring, O_RDWR or O_CREAT, 0o644)
  if newFd < 0:
    raiseOSError(osLastError(), "Failed to create next slab segment " & newPath)
  if fdSizeChecked(newFd) != 0'i64:
    ftruncateChecked(newFd, 0'i64)
    fsyncChecked(newFd)
  fsyncDirectory(ds.dir)

  ds.segments[newSegId] = PackSegmentInfo(
    segId: newSegId,
    fd: newFd,
    committedBytes: 0'u64,
    queuedEndOffset: 0'u64,
    sealed: false,
    unlinked: false
  )
  ds.ridxNoteSealed(oldSegId)
  ds.activeSegId = newSegId
  ds.packPath = newPath
  ds.packFd = newFd
  ds.packEndOffset = 0'u64

  if emitWalFrame:
    var body: seq[byte]
    body.putU32BE(oldSegId)
    body.putU64BE(sealedBytes)
    body.putU32BE(newSegId)
    ds.queueWalFrame(walRollPackSegment, body)

  ds.ridxSealPending()
  newSegId

proc queuePackRecord(ds: RoCaosDiskStore, kind: uint8, uncompressedLen: int,
                     oid256, baseBlobOid: Digest256,
                     rawOrDeltaBytes: openArray[byte]): PackSlabLoc =
  let rec = encodePackDeltaRecord(kind, uncompressedLen, oid256, baseBlobOid, rawOrDeltaBytes)
  var curSeg = ds.segments[ds.activeSegId]
  # Roll over when non-empty active segment would exceed `maxSegmentBytes`
  # (allowing a single jumbo record `> maxSegmentBytes` onto an empty `queuedEndOffset == 0` segment).
  if curSeg.queuedEndOffset > 0'u64 and
     curSeg.queuedEndOffset + uint64(rec.len) > uint64(ds.maxSegmentBytes):
    discard ds.rollPackSegment(emitWalFrame = true)
    curSeg = ds.segments[ds.activeSegId]

  let segId = ds.activeSegId
  let off = curSeg.queuedEndOffset
  for b in rec:
    curSeg.pendingBytes.add(b)
  curSeg.queuedEndOffset += uint64(rec.len)
  ds.packEndOffset = curSeg.queuedEndOffset

  ds.segments[segId] = curSeg
  attachPackRecord(ds.segments, ds.packObjectLocs, ds.packBlobLocs, ds.snapColdSegs, oid256, PackRecordMeta(
    segId: segId,
    offset: off,
    recBytes: rec.len,
    rpkKind: kind,
    uncompressedLen: uncompressedLen,
    baseOid: (if isDeltaKind(kind): baseBlobOid else: default(Digest256))
  ))
  ds.store.setPackBlobDiskLoc(oid256, segId, off)
  ds.ridxNoteRecord(segId, oid256)
  (segId, off)

proc queueCells(ds: RoCaosDiskStore, cells: openArray[RoCaosCell]): uint64 =
  result = ds.cellsEndCount
  for cell in cells:
    ds.pendingCellsBytes.putCell64(cell)
  ds.cellsEndCount += uint64(cells.len)

proc queuePageAlignCells(ds: RoCaosDiskStore) =
  ## Pads `cells.slab` to a `4,096-byte` (`64`-cell) page boundary on checkpoint / epoch flush.
  let rem = int(ds.cellsEndCount mod uint64(CellsPerPage))
  if rem != 0:
    let padCells = CellsPerPage - rem
    for _ in 0 ..< (padCells * CellBytes):
      ds.pendingCellsBytes.add(0'u8)
    ds.cellsEndCount += uint64(padCells)

proc maybeAutoSync(ds: RoCaosDiskStore) {.inline.} =
  if ds.syncEveryCommit:
    ds.syncOrdered()
    if ds.snapshotEveryWalFrames > 0 and ds.walFramesSinceSnapshot >= ds.snapshotEveryWalFrames:
      ds.writeIndexSnapshot()

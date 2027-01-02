# Included by `rocaos_disk.nim`: appending and rolling `handles.<seq>.wal`.

proc queueWalFrame(ds: RoCaosDiskStore, op: WalOpKind, opPayload: openArray[byte]) =
  let frame = encodeWalRecordFrame(
    op = op,
    ringKind = ds.store.ringKind,
    graceEpochs = ds.store.graceEpochs,
    activeSegId = ds.activeSegId,
    packEndOffset = ds.packEndOffset,
    cellsEndCount = ds.cellsEndCount,
    opPayload = opPayload
  )
  for b in frame: ds.pendingWalBytes.add(b)
  ds.walEndOffset += uint64(frame.len)
  inc ds.walFramesSinceSnapshot

proc rollWalSegment(ds: RoCaosDiskStore) =
  ## Seals the active WAL segment and starts the next one with a header frame that names the
  ## sealed segment's length and last tag, so a lost or shortened predecessor is detected.
  fsyncChecked(ds.walFd)
  var body: seq[byte]
  body.putU32BE(ds.walSegId)
  body.putU64BE(ds.walSegBytes)
  var tag: array[16, byte]
  if ds.walSegBytes >= uint64(RecordTagBytes):
    let got = preadExactFd(ds.walFd, int64(ds.walSegBytes) - RecordTagBytes, RecordTagBytes)
    checkDiskInvariant(got.len == RecordTagBytes, "Short read of WAL tail tag")
    for i in 0 ..< RecordTagBytes: tag[i] = got[i]
  for b in tag: body.add(b)
  let header = encodeWalRecordFrame(
    walSegmentHeader, ds.store.ringKind, ds.store.graceEpochs, ds.activeSegId,
    ds.packEndOffset, ds.cellsEndCount, body)

  let newId = ds.walSegId + 1'u32
  let path = walSegmentPath(ds.dir, newId)
  let fd = posix.open(path.cstring, O_RDWR or O_CREAT or O_TRUNC, 0o644)
  if fd < 0:
    raiseOSError(osLastError(), "Failed to create WAL segment " & path)
  try:
    writeAllFd(fd, header)
    fsyncChecked(fd)
  except CatchableError:
    discard posix.close(fd)
    raise
  fsyncDirectory(ds.dir)
  discard posix.close(ds.walFd)
  ds.walFd = fd
  ds.walPath = path
  ds.walSegId = newId
  ds.walSegBytes = uint64(header.len)

proc writePendingWalFrames(ds: RoCaosDiskStore) =
  ## Appends the queued frames, rolling on frame boundaries, and `fsync`s them. The legacy
  ## `handles.wal` is never appended to.
  proc appendRun(count: int) =
    if count > 0:
      writeAllFd(ds.walFd, ds.pendingWalBytes.toOpenArray(0, count - 1))
      ds.walSegBytes += uint64(count)
      ds.pendingWalBytes = ds.pendingWalBytes[count .. ^1]
  var pos = 0
  while pos < ds.pendingWalBytes.len:
    var lenPos = pos + 4
    var bodyLen: uint32
    checkDiskInvariant(readU32BE(ds.pendingWalBytes, lenPos, bodyLen), "Bad queued WAL frame")
    if ds.walSegId == 0'u32 or ds.walSegBytes + uint64(pos) >= uint64(ds.maxWalSegmentBytes):
      appendRun(pos)
      pos = 0
      ds.rollWalSegment()
    pos += WalHeaderBytes + int(bodyLen) + RecordTagBytes
  appendRun(pos)
  fsyncChecked(ds.walFd)
  inc ds.fsyncCountWal
  ds.walEndOffset = ds.walSegBytes

proc flushDirtyTouchesToWal(ds: RoCaosDiskStore) =
  if ds.dirtyTouchedInEpoch.len == 0:
    return
  var body = newSeqOfCap[byte](8 + ds.dirtyTouchedInEpoch.len * 32)
  body.putI32BE(int32(ds.store.currentEpoch))
  body.putU32BE(uint32(ds.dirtyTouchedInEpoch.len))
  for oid in ds.dirtyTouchedInEpoch:
    body.putBytes32(oid)
  ds.dirtyTouchedInEpoch.clear()
  ds.queueWalFrame(walTouchGitObjects, body)

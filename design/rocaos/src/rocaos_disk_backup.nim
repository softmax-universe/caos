# Included by `rocaos_disk.nim`: point-in-time hot backup.

type HotBackupStats* = object
  filesLinked*, filesCopied*: int
  bytesLinked*, bytesCopied*: int64
  activeSegId*: uint32
  activeSegBytes*: uint64 ## Watermark of the copied active segment
  cellsCount*: uint64     ## Watermark of the copied `cells.slab`

proc c_link(oldname, newname: cstring): cint {.importc: "link", header: "<unistd.h>".}

proc backupCopy(src, dst: string, limit: int64, stats: var HotBackupStats) =
  ## The first `limit` bytes of `src` (all of it when negative), keeping holes, durably.
  let inFd = posix.open(src.cstring, O_RDONLY)
  if inFd < 0:
    raiseOSError(osLastError(), "backup cannot open " & src)
  defer: discard posix.close(inFd)
  let outFd = posix.open(dst.cstring, O_WRONLY or O_CREAT or O_EXCL, 0o644)
  if outFd < 0:
    raiseOSError(osLastError(), "backup cannot create " & dst)
  defer: discard posix.close(outFd)
  let size = if limit < 0: fdSizeChecked(inFd) else: limit
  ftruncateChecked(outFd, size)
  var at = 0'i64
  while at < size:
    let block4k = preadExactFd(inFd, at, int(min(int64(PageBytes), size - at)))
    checkDiskInvariant(block4k.len > 0, "backup source is shorter than its watermark: " & src)
    var nonZero = false
    for b in block4k:
      if b != 0:
        nonZero = true
        break
    if nonZero:
      var done = 0
      while done < block4k.len:
        let rc = posix.pwrite(outFd, unsafeAddr block4k[done], block4k.len - done,
                              Off(at + done))
        if rc < 0:
          if errno == EINTR: continue
          raiseOSError(osLastError(), "backup cannot write " & dst)
        done += rc
      stats.bytesCopied += block4k.len
    at += block4k.len
  fsyncChecked(outFd)
  inc stats.filesCopied

proc backupLinkOrCopy(src, dst: string, stats: var HotBackupStats) =
  ## For files that are never written again: a hard link, or a copy where links cannot work.
  if c_link(src.cstring, dst.cstring) == 0:
    inc stats.filesLinked
    stats.bytesLinked += getFileSize(dst)
  elif errno in [EXDEV, EPERM, EMLINK, ENOSYS, EOPNOTSUPP]:
    backupCopy(src, dst, -1, stats)
  else:
    raiseOSError(osLastError(), "backup cannot link " & src)

proc hotBackup*(ds: RoCaosDiskStore, dstDir: string): HotBackupStats =
  ## Writes `index.snap`, then clones the store as of that checkpoint into `dstDir`, which must
  ## not exist or be empty. A writer call: snapshot readers go on undisturbed, the next write
  ## waits. The clone appears under its name only once complete and durable.
  ds.checkNotPoisoned()
  doAssert ds != nil and ds.isOpen, "RoCaosDiskStore is closed"
  var dst = absolutePath(dstDir)
  normalizePath(dst)
  let here = expandFilename(ds.dir)
  let parent = parentDir(dst)
  createDir(parent)
  let real = expandFilename(parent) / extractFilename(dst)
  if real == here or real.startsWith(here & DirSep):
    raise newException(ValueError, "backup destination is inside the store: " & dstDir)
  if fileExists(real) or (dirExists(real) and toSeq(walkDir(real)).len > 0):
    raise newException(ValueError, "backup destination exists and is not empty: " & dstDir)

  ds.writeIndexSnapshot()
  result.activeSegId = ds.activeSegId
  result.activeSegBytes = ds.packEndOffset
  result.cellsCount = ds.cellsEndCount

  let partial = real & ".partial-" & $getCurrentProcessId()
  removeDir(partial)
  createDir(partial)
  var complete = false
  defer:
    if not complete: removeDir(partial)

  for segId, seg in ds.segments:
    if seg.unlinked: continue
    let name = packSegmentFileName(segId)
    if segId == ds.activeSegId:
      backupCopy(ds.dir / name, partial / name, int64(ds.packEndOffset), result)
    else:
      backupLinkOrCopy(ds.dir / name, partial / name, result)
      if fileExists(ridxPath(ds.dir, segId)):
        backupLinkOrCopy(ridxPath(ds.dir, segId), ridxPath(partial, segId), result)
  for id in ds.walFirstSegId .. ds.walSegId:
    let limit = if id == ds.walSegId: int64(ds.walEndOffset) else: -1'i64
    if id == ds.walSegId or fileExists(walSegmentPath(ds.dir, id)):
      backupCopy(walSegmentPath(ds.dir, id), walSegmentPath(partial, id), limit, result)
  backupCopy(ds.cellsPath, partial / CellsSlabFileName,
             int64(ds.cellsEndCount) * CellBytes, result)
  backupCopy(ds.snapPath, partial / IndexSnapshotFileName, -1, result)
  # Settings kept beside the engine's files (`rocaos-cli.conf`).
  for kind, path in walkDir(ds.dir):
    if kind == pcFile and path.endsWith(".conf"):
      backupCopy(path, partial / extractFilename(path), -1, result)

  fsyncDirectory(partial)
  if c_rename_atomic(partial.cstring, real.cstring) != 0:
    raiseOSError(osLastError(), "backup cannot rename into place: " & dstDir)
  complete = true
  fsyncDirectory(parentDir(real))

# Included by `rocaos_disk.nim`: big-endian serialization and POSIX file I/O helpers.

# ---------------------------------------------------------------------------
# 1. Low-Level Big-Endian Serialization & POSIX File I/O Helpers
# ---------------------------------------------------------------------------

proc c_rename_atomic(oldname, newname: cstring): cint {.importc: "rename", header: "<stdio.h>".}

func putU16BE(dst: var seq[byte], v: uint16) {.inline.} =
  dst.add(byte((v shr 8) and 0xFF'u16))
  dst.add(byte(v and 0xFF'u16))

func putU32BE(dst: var seq[byte], v: uint32) {.inline.} =
  dst.add(byte((v shr 24) and 0xFF'u32))
  dst.add(byte((v shr 16) and 0xFF'u32))
  dst.add(byte((v shr 8) and 0xFF'u32))
  dst.add(byte(v and 0xFF'u32))

func putI32BE(dst: var seq[byte], v: int32) {.inline.} =
  dst.putU32BE(cast[uint32](v))

func putU64BE(dst: var seq[byte], v: uint64) {.inline.} =
  for shift in [56, 48, 40, 32, 24, 16, 8, 0]:
    dst.add(byte((v shr uint64(shift)) and 0xFF'u64))

func putI64BE(dst: var seq[byte], v: int64) {.inline.} =
  dst.putU64BE(cast[uint64](v))

func putString16(dst: var seq[byte], s: string) {.inline.} =
  doAssert s.len <= 65535
  dst.putU16BE(uint16(s.len))
  for ch in s:
    dst.add(byte(ord(ch)))

func putBytes32(dst: var seq[byte], b32: array[32, byte]) {.inline.} =
  for b in b32:
    dst.add(b)

func putCell64(dst: var seq[byte], cell: RoCaosCell) {.inline.} =
  for i in 0 ..< CellBytes:
    dst.add(byte(ord(cell[i])))

{.push checks: off.}
func readU16BE(src: openArray[byte], pos: var int, outVal: var uint16): bool {.inline.} =
  if pos + 2 > src.len: return false
  outVal = (uint16(src[pos]) shl 8) or uint16(src[pos + 1])
  pos += 2
  true

func readU32BE(src: openArray[byte], pos: var int, outVal: var uint32): bool {.inline.} =
  if pos + 4 > src.len: return false
  outVal = (uint32(src[pos]) shl 24) or (uint32(src[pos + 1]) shl 16) or
           (uint32(src[pos + 2]) shl 8) or uint32(src[pos + 3])
  pos += 4
  true

func readI32BE(src: openArray[byte], pos: var int, outVal: var int32): bool {.inline.} =
  var u: uint32
  if not readU32BE(src, pos, u): return false
  outVal = cast[int32](u)
  true

func readU64BE(src: openArray[byte], pos: var int, outVal: var uint64): bool {.inline.} =
  if pos + 8 > src.len: return false
  var r = 0'u64
  for i in 0 ..< 8:
    r = (r shl 8) or uint64(src[pos + i])
  pos += 8
  outVal = r
  true

func readI64BE(src: openArray[byte], pos: var int, outVal: var int64): bool {.inline.} =
  var u: uint64
  if not readU64BE(src, pos, u): return false
  outVal = cast[int64](u)
  true

proc readString16(src: openArray[byte], pos: var int, outStr: var string): bool {.inline.} =
  var slen: uint16
  if not readU16BE(src, pos, slen): return false
  let n = int(slen)
  if pos + n > src.len: return false
  outStr = newString(n)
  if n > 0:
    copyMem(addr outStr[0], unsafeAddr src[pos], n)
  pos += n
  true

proc readBytesFixed[N: static[int]](src: openArray[byte], pos: var int,
                                    outArr: var array[N, byte]): bool {.inline.} =
  if pos + N > src.len: return false
  when N > 0:
    copyMem(addr outArr[0], unsafeAddr src[pos], N)
  pos += N
  true

proc readCell64(src: openArray[byte], pos: var int, outCell: var RoCaosCell): bool {.inline.} =
  if pos + CellBytes > src.len: return false
  copyMem(addr outCell[0], unsafeAddr src[pos], CellBytes)
  pos += CellBytes
  true
{.pop.}

func computeTag16(data: openArray[byte]): array[16, byte] {.inline.} =
  let d = sha256Digest(data)
  for i in 0 ..< 16:
    result[i] = d[i]

func isZeroDigest(d: Digest256): bool {.inline.} =
  for b in d:
    if b != 0'u8: return false
  true

func isZeroPadCell*(cell: RoCaosCell): bool {.inline.} =
  for ch in cell:
    if ch != '\0': return false
  true

proc writeAllFd(fd: cint, data: openArray[byte]) =
  var written = 0
  while written < data.len:
    let rc = posix.write(fd, unsafeAddr data[written], data.len - written)
    if rc < 0:
      if errno == EINTR:
        continue
      raiseOSError(osLastError(), "posix.write failed on slab/wal fd")
    if rc == 0:
      raise newException(IOError, "posix.write returned 0 bytes on slab/wal fd")
    written += rc

proc fsyncChecked(fd: cint) =
  while true:
    let rc = posix.fsync(fd)
    if rc == 0:
      return
    if errno == EINTR:
      continue
    raiseOSError(osLastError(), "posix.fsync failed")

proc ftruncateChecked(fd: cint, targetLen: int64) =
  while true:
    let rc = posix.ftruncate(fd, Off(targetLen))
    if rc == 0:
      return
    if errno == EINTR:
      continue
    raiseOSError(osLastError(), "posix.ftruncate failed")

proc seekEndChecked(fd: cint): int64 =
  let pos = posix.lseek(fd, Off(0), SEEK_END)
  if pos < 0:
    raiseOSError(osLastError(), "posix.lseek(SEEK_END) failed")
  int64(pos)

proc fdSizeChecked(fd: cint): int64 =
  var st: Stat
  if posix.fstat(fd, st) != 0:
    raiseOSError(osLastError(), "posix.fstat failed")
  int64(st.st_size)

proc preadExactFd(fd: cint, startOff: int64, len: int): seq[byte] =
  if len <= 0:
    return @[]
  result = newSeq[byte](len)
  var got = 0
  while got < len:
    let rc = posix.pread(fd, addr result[got], len - got, Off(startOff + int64(got)))
    if rc < 0:
      if errno == EINTR:
        continue
      raiseOSError(osLastError(), "posix.pread failed")
    if rc == 0:
      result.setLen(got)
      break
    got += rc

proc readEntireFd(fd: cint): seq[byte] =
  let sz = int(fdSizeChecked(fd))
  if sz <= 0:
    return @[]
  preadExactFd(fd, 0'i64, sz)

proc unlinkIdempotent(path: string): bool =
  let rc = posix.unlink(path.cstring)
  if rc == 0:
    return true
  if errno == ENOENT:
    return false
  raiseOSError(osLastError(), "posix.unlink failed on " & path)

proc fsyncDirectory(dirPath: string) =
  let dfd = posix.open(dirPath.cstring, O_RDONLY)
  if dfd >= 0:
    try:
      fsyncChecked(dfd)
    finally:
      discard posix.close(dfd)

func parsePackSegmentIdFromFileName*(fname: string, outSegId: var uint32): bool =
  ## Matches `"pack_delta.<6-digits>.slab"` with `segId >= 1`.
  if fname.len != 22:
    return false
  if not fname.startsWith("pack_delta.") or not fname.endsWith(".slab"):
    return false
  var acc = 0'u64
  for i in 11 ..< 17:
    let ch = fname[i]
    if ch notin {'0' .. '9'}:
      return false
    acc = acc * 10'u64 + uint64(ord(ch) - ord('0'))
  if acc == 0'u64 or acc > uint64(high(uint32)):
    return false
  outSegId = uint32(acc)
  true

proc packSegmentPath*(ds: RoCaosDiskStore, segId: uint32 = 0'u32): string =
  let id = if segId == 0'u32: ds.activeSegId else: segId
  packSegmentPath(ds.dir, id)

proc activeSegmentIds*(ds: RoCaosDiskStore): seq[uint32] =
  ## Returns all currently non-unlinked segment IDs in ascending order.
  for segId, seg in ds.segments:
    if not seg.unlinked:
      result.add(segId)
  result.sort()

func walSegmentFileName*(segId: uint32): string =
  if segId == 0'u32: HandlesWalFileName
  else: "handles." & align($segId, 6, '0') & ".wal"

func walSegmentPath*(dir: string, segId: uint32): string =
  dir / walSegmentFileName(segId)

func parseWalSegmentIdFromFileName*(fname: string, outSegId: var uint32): bool =
  ## Matches `"handles.wal"` (segment `0`) and `"handles.<seq>.wal"` with `seq >= 1`.
  if fname == HandlesWalFileName:
    outSegId = 0'u32
    return true
  if fname.len < 18 or fname.len > 22 or not fname.startsWith("handles.") or
     not fname.endsWith(".wal"):
    return false
  var acc = 0'u64
  for i in 8 ..< fname.len - 4:
    if fname[i] notin {'0' .. '9'}:
      return false
    acc = acc * 10'u64 + uint64(ord(fname[i]) - ord('0'))
  if acc == 0'u64 or acc > uint64(high(uint32)) or walSegmentFileName(uint32(acc)) != fname:
    return false
  outSegId = uint32(acc)
  true

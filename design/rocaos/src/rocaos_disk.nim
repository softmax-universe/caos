## RoCAOS Production `ext4` Append-Only Disk Engine (`pack_delta.<seg>.slab`, `cells.slab`,
## `handles.<seq>.wal`, `index.snap`), Zero-Move Segment GC & Sparse Evacuation, `O(tail)` Snapshot
## Startup, Full `256-Bit` Git Object Support (`blob`, `tree`, `commit`, `160000` Gitlinks),
## Strict Ordered `fsync` Crash-Closure Recovery, and Loopback UDP Transport (`Nim 2.2.6`).
##
## Implements CAOS's `ext4` ordered crash-closure, live-reader-safe segment reclamation (`P10`),
## write-barrier closure (`P2`), two-stage tombstone/revival GC (`P1`, `P3`, `P5`), and
## compare-and-swap ref updates (`P8`) (`design/loose-object-store.md` & `design/caos-store-and-gc.md`):
##   1. `pack_delta.000001.slab`, `pack_delta.000002.slab`, ...: Rolling append-only `RPK1`
##      slab segments (`FullBase` blob, `RefDelta` blob, `FullGitTree`, `FullGitCommit`) with
##      128-bit SHA-256 record tags. Sealed `(segId, offset)` coordinates never move under live
##      readers; Stage-2 GC physically `unlink`s zero-live sealed segments, and
##      `compactSparseSegments` evacuates sparse sealed segments with strict crash ordering:
##      `fsync(activeSeg) -> write+fsync(walEvacuatePackSegment) -> unlink(oldSeg) + fsyncDir`.
##   2. `cells.slab`: Append-only `64-byte` `RoCaosCell` stream (`4,096-byte` page-aligned on
##      checkpoint/epoch flush, readable via `std/memfiles` `mmap` or `pread`). Cell indices are
##      stable; dead blocks are dropped by a sparse rewrite after a checkpoint.
##   3. `handles.<seq>.wal`: Rolling `RWL1` transactional journal with 128-bit SHA-256 tags, under
##      one writer (`rocaos.lock`); see `docs/ROLLING_WAL_AND_LOCKING.md`.
##   4. `index.snap`: Atomic `RIS1` startup index snapshot with 128-bit SHA-256 trailer chained
##      to the WAL, enabling `< 20 ms` `O(tail)` cold startup with automatic fallback to
##      byte-`0` full cold replay on any corruption or active-tail mismatch.

import std/[algorithm, memfiles, nativesockets, net, os, posix, sequtils, sets, strutils, tables]
import ./[rocaos_crypto, rocaos_deflate, rocaos_git_delta, rocaos_cell, rocaos_store]

func packSegmentFileName*(segId: uint32): string =
  doAssert segId >= 1'u32, "Segment IDs must be >= 1"
  "pack_delta." & align($segId, 6, '0') & ".slab"

func packSegmentPath*(dir: string, segId: uint32): string =
  dir / packSegmentFileName(segId)

const
  DefaultMaxSegmentBytes* = 256'i64 * 1024 * 1024 ## 256 MiB default rolling slab segment cap
  MinMaxSegmentBytes*     = 512'i64

  PackSlabFileName*       = "pack_delta.000001.slab"
  CellsSlabFileName*      = "cells.slab"
  HandlesWalFileName*     = "handles.wal" ## Legacy single-file WAL, replayed as segment `0`
  WriterLockFileName*     = "rocaos.lock"
  CellsSlabTmpPrefix      = "cells.slab.tmp."

  DefaultMaxWalSegmentBytes* = 64'i64 * 1024 * 1024
  MinMaxWalSegmentBytes*     = 4096'i64
  CellReclaimMinBytes        = 64'i64 * 1024 ## Smallest dead space worth a `cells.slab` rewrite
  IndexSnapshotFileName*  = "index.snap"
  IndexSnapshotTmpPrefix  = "index.snap.tmp."

  PackRecordMagic    = ['R', 'P', 'K', '1']
  WalRecordMagic     = ['R', 'W', 'L', '1']
  IndexSnapshotMagic = ['R', 'I', 'S', '1']
  IndexSnapshotVersion = 1'u32           ## SHA-256-only store (readable by earlier builds)
  IndexSnapshotVersionSha1 = 2'u32       ## Same layout; marks presence of SHA-1 keys or refs
  IndexSnapshotVersionRecipes = 4'u32    ## Physical record table plus tree-recipe id set
  IndexSnapshotVersionFramed = 3'u32     ## Adds the physical record table (compressed/delta records)
  IndexSnapshotVersionWorkspaces = 5'u32 ## Adds pinned mount snapshots & LtHash1024 workspaces
  IndexSnapshotVersionSegmentedWal = 6'u32
    ## Records the covered WAL segment; carries every section above. Written unless a commit
    ## horizon was ever set, so such stores stay readable by earlier builds.
  IndexSnapshotVersionHorizon = 7'u32
    ## `v6` plus `commitHorizonDepth` after the WAL segment id; history may be shallow.

  PackKindFullBase*      = 0'u8 ## Full Git blob (`gokBlob`)
  PackKindRefDelta*      = 1'u8 ## Standard Git `REF_DELTA` blob (`gokBlob`)
  PackKindFullGitTree*   = 2'u8 ## Full Git tree (`gokTree`, incl. `160000` gitlinks)
  PackKindFullGitCommit* = 3'u8 ## Full Git commit (`gokCommit`)
  PackKindSha1Blob*      = 4'u8 ## Full Git blob in the SHA-1 namespace
  PackKindSha1Tree*      = 5'u8 ## Full Git tree in the SHA-1 namespace
  PackKindSha1Commit*    = 6'u8 ## Full Git commit in the SHA-1 namespace
  PackFlagDelta* = 0x20'u8
    ## Payload is `gitformat-pack(5)` delta bytecode against the header's base oid; the loader
    ## applies it and returns the full object. (Kind `1` is the handle path's `REF_DELTA`.)
  PackFlagZlib* = 0x40'u8 ## Payload is one RFC 1950 zlib stream
  PackKinds = block:
    var kinds = {PackKindFullBase .. PackKindSha1Commit}
    for k in [0'u8, 2, 3, 4, 5, 6]:
      for flags in [PackFlagDelta, PackFlagZlib, PackFlagDelta or PackFlagZlib]:
        kinds.incl(k or flags)
    kinds

  MinDeltaObjectBytes = 64
  MaxDeltaObjectBytes = 32 * 1024 * 1024
  DeltaCandidatesPerBucket = 8
  DeltaSizeBuckets = 32

  PackHeaderBytes* = 77 ## 4B magic + 1B kind + 4B uncompLen + 4B payloadLen + 32B oid + 32B baseOid
  RecordTagBytes*  = 16
  PackMinRecordBytes* = PackHeaderBytes + RecordTagBytes ## 93 B

  WalHeaderBytes* = 8 ## 4B magic + 4B bodyLen
  WalCommonBodyHeaderBytes = 24 ## 1B op + 1B ringKind + 2B graceEpochs + 4B activeSegId + 8B packEnd + 8B cellsEnd
  WalMinRecordBytes* = WalHeaderBytes + WalCommonBodyHeaderBytes + RecordTagBytes ## 48 B

  MaxSlabPayloadBytes* = 128 * 1024 * 1024 ## 128 MiB sanity cap per single record
  Ext4SuperMagic* = 0xEF53'i64

func isFramedKind(kind: uint8): bool {.inline.} =
  kind >= PackFlagDelta

func isDeltaKind*(kind: uint8): bool {.inline.} =
  kind == PackKindRefDelta or (kind and PackFlagDelta) != 0'u8

func fullKindOf*(kind: uint8): uint8 {.inline.} =
  ## The plain object kind (`0`, `2`..`6`) behind a record tag.
  if kind == PackKindRefDelta: PackKindFullBase else: kind and 0x1F'u8

type
  RoCaosLockedError* = object of IOError
    ## Another writer holds `<dir>/rocaos.lock`. Nothing on disk was touched.

  RoCaosCorruptionError* = object of IOError
    ## Raised when mid-file on-disk corruption (or missing committed slab files) is detected
    ## ahead of valid trailing frames/records; startup refuses with zero on-disk mutations.

  PackSlabLoc* = tuple[segId: uint32, offset: uint64]

  WalOpKind* = enum
    walRegisterHandle      = 0'u8
    walPutEntry            = 1'u8
    walDeleteEntry         = 2'u8
    walSealHandle          = 3'u8
    walAdvanceEpoch        = 4'u8
    walGcStage1            = 5'u8
    walGcStage2            = 6'u8
    walRollPackSegment     = 7'u8
    walUnlinkPackSegment   = 8'u8
    walEvacuatePackSegment = 9'u8
    walPostGitObject256    = 10'u8
    walPinGitRef256        = 11'u8
    walUnpinGitRef256      = 12'u8
    walTouchGitObjects     = 13'u8
    walPublishTreeRecipes  = 14'u8
    walCreateWorkspace     = 15'u8
    walWorkspacePutLeaf    = 16'u8
    walWorkspaceDeleteLeaf = 17'u8
    walWorkspaceMount      = 18'u8
    walWorkspaceUnmount    = 19'u8
    walWorkspaceMoveMount  = 20'u8
    walWorkspaceBatchApply = 21'u8
    walSegmentHeader       = 22'u8 ## First frame of a rolled segment; chains it to its predecessor
    walSetCommitHorizon    = 23'u8

  WalPutSubKind = enum
    wpskApplyCellCommit = 0'u8
    wpskBulkOrPackDelta = 1'u8
    wpskCurryMount      = 2'u8

  DiskPackRecord* = object
    segId*: uint32
    offset*: uint64
    endOffset*: uint64
    kind*: uint8
    uncompressedLen*: int
    payloadLen*: int
    gitBlobOid*: Digest256
    baseBlobOid*: Digest256
    rawOrDeltaBytes*: seq[byte]

  PackSegmentInfo* = object
    segId*: uint32
    fd*: cint
    committedBytes*: uint64
    queuedEndOffset*: uint64
    pendingBytes*: seq[byte]
    sealed*: bool
    unlinked*: bool
    nonReclaimedRecordCount*: int
    nonReclaimedRecordBytes*: int64

  PackRecordMeta* = object
    segId*: uint32
    offset*: uint64
    recBytes*: int
    rpkKind*: uint8
    uncompressedLen*: int
    baseOid*: Digest256

  SegmentCompactionStats* = object
    segmentsEvaluated*: int
    segmentsCompacted*: int
    recordsEvacuated*: int
    bytesCopiedForward*: int64
    bytesReclaimedOnDisk*: int64

  DiskRecoveryReport* = object
    hadTruncation*: bool
    usedIndexSnapshot*: bool
    snapshotFallbackUsed*: bool
    packBytesTruncated*: int64
    cellsBytesTruncated*: int64
    walBytesTruncated*: int64
    packRecordsValid*: int
    cellsValid*: int
    walRecordsReplayed*: int
    walFramesRolledBack*: int
    orphanSegmentsUnlinked*: int
    pendingUnlinksCompleted*: int

  PhysicalDiskUsage* = object
    apparentBytes*: int64
    physicalBytes*: int64 ## Exact `st_blocks * 512` allocated on `ext4`
    inodeCount*: int
    regularFileCount*: int
    directoryCount*: int

  DeltaCandidate = tuple[oid: Digest256, len: int, sketch: DeltaSketch]

  RoCaosDiskStore* = ref object
    deltaCandidates: array[6, array[DeltaSizeBuckets, seq[DeltaCandidate]]]
      ## Recent `/object` writes per (kind, hash namespace, log2(size)); in memory only.
    lastRecipeByDir: Table[string, Digest256]
      ## Delta-base hint for the next checkpoint, per (namespace, directory); in memory only.
    deltaBaseCache: Table[Digest256, seq[byte]]
      ## Verified unpacked base payloads (`depth >= 1` only; leaf `GET`s still `pread` & verify tag).
    deltaBaseOrder: seq[Digest256]
    deltaBaseOrderHead: int
    deltaBaseBytes: int
    dir*: string
    packPath*: string
    cellsPath*: string
    walPath*: string
    snapPath*: string
    packFd*: cint
    cellsFd*: cint
    walFd*: cint
    isOpen*: bool
    syncEveryCommit*: bool
    maxSegmentBytes*: int64
    snapshotEveryWalFrames*: int
    walFramesSinceSnapshot*: int
    snapshotWriteSeq: uint64
    activeSegId*: uint32
    segments*: Table[uint32, PackSegmentInfo]
    segmentsUnlinkedTotal*: int
    store*: RoCaosStore

    packEndOffset*: uint64
    cellsEndCount*: uint64
    walEndOffset*: uint64 ## End of the active WAL segment, pending frames included

    maxWalSegmentBytes*: int64
    walSegId*: uint32 ## Active WAL segment; `0` is the legacy `handles.wal`
    walFirstSegId*: uint32 ## Oldest WAL segment on disk
    walSegBytes: uint64 ## Bytes written to the active WAL segment
    walHistoryPruned*: bool ## Older segments are gone: `index.snap` holds the only copy of the prefix
    lockFd: cint
    lockOwnerPid: int

    pendingCellsBytes: seq[byte]
    pendingWalBytes: seq[byte]
    dirtyTouchedInEpoch: HashSet[Digest256]

    packObjectLocs*: Table[Digest256, PackRecordMeta]
    packBlobLocs*: Table[Digest256, PackSlabLoc]
    canonicalCellSpans*: Table[CanonicalC32, tuple[startIdx: uint64, count: uint16]]
    coordPathMap*: Table[tuple[handleId: string, coords: ArgTreeCoords5], string]

    fsyncCountPack*: int
    fsyncCountCells*: int
    fsyncCountWal*: int
    fsyncCountSnap*: int
    lastRecovery*: DiskRecoveryReport

  RoCaosUdpEndpoint* = ref object
    sock*: Socket
    host*: string
    port*: Port
    overlayIpv6*: OverlayIPv6
    isOpen*: bool
    packetsSent*: int
    packetsReceived*: int
    malformedDatagramsDropped*: int
    bytesSent*: int
    bytesReceived*: int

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

# ---------------------------------------------------------------------------
# 1B. Multi-Process Writer Exclusion (`<dir>/rocaos.lock`)
# ---------------------------------------------------------------------------

proc c_flock(fd, operation: cint): cint {.importc: "flock", header: "<sys/file.h>".}
var
  LOCK_EX {.importc, header: "<sys/file.h>".}: cint
  LOCK_NB {.importc, header: "<sys/file.h>".}: cint
  LOCK_UN {.importc, header: "<sys/file.h>".}: cint
  O_CLOEXEC_FLAG {.importc: "O_CLOEXEC", header: "<fcntl.h>".}: cint

proc acquireWriterLock(dir: string): tuple[fd: cint, created: bool] =
  ## Non-blocking exclusive `flock`. It belongs to the open file description, so a second
  ## writer in the same process conflicts exactly like one in another process.
  let path = dir / WriterLockFileName
  while true:
    var created = false
    var fd = posix.open(path.cstring, O_RDWR or O_CLOEXEC_FLAG)
    if fd < 0 and errno == ENOENT:
      fd = posix.open(path.cstring, O_RDWR or O_CREAT or O_EXCL or O_CLOEXEC_FLAG, 0o644)
      if fd < 0 and errno == EEXIST:
        continue
      created = true
    if fd < 0:
      raiseOSError(osLastError(), "Failed to open writer lock " & path)
    if c_flock(fd, LOCK_EX or LOCK_NB) != 0:
      let err = osLastError()
      discard posix.close(fd)
      if int32(err) == EWOULDBLOCK:
        raise newException(RoCaosLockedError,
          "RoCAOS store is locked by another writer: " & path)
      if int32(err) == EINTR:
        continue
      raiseOSError(err, "flock failed on " & path)
    # A failed open may have removed the file between our `open` and `flock`.
    var held, named: Stat
    if posix.fstat(fd, held) != 0 or posix.stat(path.cstring, named) != 0 or
       held.st_ino != named.st_ino or held.st_dev != named.st_dev:
      discard posix.close(fd)
      continue
    return (fd, created)

# ---------------------------------------------------------------------------
# 2. Linux `statfs` `ext4` Verification & Physical `st_blocks * 512` Inspector
# ---------------------------------------------------------------------------

type
  LinuxStatfs {.importc: "struct statfs", header: "<sys/statfs.h>", pure, incompleteStruct.} = object
    f_type: clong
    f_bsize: clong

proc c_statfs(path: cstring, buf: var LinuxStatfs): cint {.importc: "statfs", header: "<sys/statfs.h>".}

proc verifyExt4Filesystem*(path: string): tuple[isExt4: bool, fsMagicHex: string, blockSize: int] =
  ## Verifies via Linux `statfs(2)` that `path` resides on an `ext4` (`0xEF53`) volume.
  var sfs: LinuxStatfs
  if c_statfs(path.cstring, sfs) != 0:
    raiseOSError(osLastError(), "statfs failed on " & path)
  let magic = int64(uint64(sfs.f_type) and 0xFFFFFFFF'u64)
  (magic == Ext4SuperMagic, "0x" & toHex(magic, 4).toLowerAscii(), int(sfs.f_bsize))

proc measureDirPhysicalDisk*(rootDir: string): PhysicalDiskUsage =
  ## Walks `rootDir` using `posix.lstat`, measuring exact physical `st_blocks * 512` bytes
  ## allocated by `ext4` and unique `(st_dev, st_ino)` inode counts (including subdirectories).
  if not dirExists(rootDir):
    return
  var seenInodes = initHashSet[tuple[dev: uint64, ino: uint64]]()
  var stack = @[rootDir]
  while stack.len > 0:
    let p = stack.pop()
    var st: Stat
    if posix.lstat(p.cstring, st) != 0:
      raiseOSError(osLastError(), "lstat failed on " & p)
    let key = (uint64(st.st_dev), uint64(st.st_ino))
    let firstSeen = key notin seenInodes
    if firstSeen:
      seenInodes.incl(key)
      inc result.inodeCount
      result.apparentBytes += int64(st.st_size)
      result.physicalBytes += int64(st.st_blocks) * 512'i64
    if S_ISDIR(st.st_mode):
      if firstSeen:
        inc result.directoryCount
      for kind, child in walkDir(p):
        discard kind
        stack.add(child)
    elif S_ISREG(st.st_mode):
      if firstSeen:
        inc result.regularFileCount

# ---------------------------------------------------------------------------
# 3. Record Framing Encoders (`pack_delta.<seg>.slab` `RPK1` & `handles.wal` `RWL1`)
# ---------------------------------------------------------------------------

func rpkKindFor(kind: GitObjectKind, sha1: bool): uint8 =
  case kind
  of gokBlob:   (if sha1: PackKindSha1Blob else: PackKindFullBase)
  of gokTree:   (if sha1: PackKindSha1Tree else: PackKindFullGitTree)
  of gokCommit: (if sha1: PackKindSha1Commit else: PackKindFullGitCommit)

func encodePackDeltaRecord*(kind: uint8, uncompressedLen: int,
                            gitBlobOid, baseBlobOid: Digest256,
                            rawOrDeltaBytes: openArray[byte]): seq[byte] =
  doAssert kind in PackKinds
  doAssert (fullKindOf(kind) >= PackKindSha1Blob) == isSha1Key(gitBlobOid)
  doAssert uncompressedLen >= 0 and rawOrDeltaBytes.len <= MaxSlabPayloadBytes
  result = newSeqOfCap[byte](PackMinRecordBytes + rawOrDeltaBytes.len)
  for ch in PackRecordMagic: result.add(byte(ord(ch)))
  result.add(kind)
  result.putU32BE(uint32(uncompressedLen))
  result.putU32BE(uint32(rawOrDeltaBytes.len))
  for b in gitBlobOid: result.add(b)
  if isDeltaKind(kind):
    for b in baseBlobOid: result.add(b)
  else:
    for _ in 0 ..< 32: result.add(0'u8)
  doAssert result.len == PackHeaderBytes
  for b in rawOrDeltaBytes: result.add(b)
  let tag = computeTag16(result)
  for b in tag: result.add(b)

func encodeWalRecordFrame(op: WalOpKind, ringKind: RingModulusKind, graceEpochs: int,
                          activeSegId: uint32, packEndOffset, cellsEndCount: uint64,
                          opPayload: openArray[byte]): seq[byte] =
  let bodyLen = WalCommonBodyHeaderBytes + opPayload.len
  result = newSeqOfCap[byte](WalHeaderBytes + bodyLen + RecordTagBytes)
  for ch in WalRecordMagic: result.add(byte(ord(ch)))
  result.putU32BE(uint32(bodyLen))
  result.add(uint8(ord(op)))
  result.add(uint8(ord(ringKind)))
  result.putU16BE(uint16(clamp(graceEpochs, 1, 65535)))
  result.putU32BE(activeSegId)
  result.putU64BE(packEndOffset)
  result.putU64BE(cellsEndCount)
  for b in opPayload: result.add(b)
  doAssert result.len == WalHeaderBytes + bodyLen
  let tag = computeTag16(result)
  for b in tag: result.add(b)

func hasRemainingRecords(cnt: uint64, minBytesPerRec: int, pos, endPos: int): bool {.inline.} =
  if pos > endPos:
    return false
  cnt <= uint64((endPos - pos) div max(1, minBytesPerRec))

func putTreeRecipe(dst: var seq[byte], oid, baseOid: Digest256,
                   base, entries: openArray[GitTreeEntry]) =
  ## `oid || baseOid || removed names || added or changed entries`: the step delta of one
  ## directory. Falls back to a zero base and every entry when that is not larger.
  var old = initTable[string, GitTreeEntry]()
  for e in base: old[e.name] = e
  var kept = initHashSet[string]()
  var changed: seq[GitTreeEntry]
  for e in entries:
    kept.incl(e.name)
    if e.name notin old or old[e.name] != e: changed.add(e)
  var removed: seq[string]
  for e in base:
    if e.name notin kept: removed.add(e.name)
  var useBase = base.len > 0 and removed.len + changed.len < entries.len
  if not useBase:
    removed = @[]
    changed = @entries
  dst.putBytes32(oid)
  dst.putBytes32(if useBase: baseOid else: default(Digest256))
  dst.putU32BE(uint32(removed.len))
  for name in removed: dst.putString16(name)
  dst.putU32BE(uint32(changed.len))
  for e in changed:
    dst.putString16(e.mode)
    dst.putString16(e.name)
    dst.putBytes32(e.childOid)

proc readTreeRecipe(src: openArray[byte], pos: var int, endPos: int,
                    objects: Table[Digest256, GitObject256Record],
                    oid, baseOid: var Digest256, entries: var seq[GitTreeEntry]): bool =
  ## Inverse of `putTreeRecipe`; the result is checked to be the canonical tree named `oid`.
  var removedCnt, changedCnt: uint32
  if not readBytesFixed[32](src, pos, oid) or not readBytesFixed[32](src, pos, baseOid) or
     not readU32BE(src, pos, removedCnt) or
     not hasRemainingRecords(uint64(removedCnt), 2, pos, endPos):
    return false
  var byName = initTable[string, GitTreeEntry]()
  if not isZeroDigest(baseOid):
    if baseOid notin objects: return false
    let base = objects[baseOid]
    if base.kind != gokTree or base.lifecycle == olcReclaimed: return false
    for e in base.treeEntries: byName[e.name] = e
  for _ in 0'u32 ..< removedCnt:
    var name: string
    if not readString16(src, pos, name) or name notin byName: return false
    byName.del(name)
  if not readU32BE(src, pos, changedCnt) or
     not hasRemainingRecords(uint64(changedCnt), 36, pos, endPos):
    return false
  for _ in 0'u32 ..< changedCnt:
    var e: GitTreeEntry
    if not readString16(src, pos, e.mode) or not readString16(src, pos, e.name) or
       not readBytesFixed[32](src, pos, e.childOid):
      return false
    byName[e.name] = e
  entries = @[]
  for e in byName.values: entries.add(e)
  entries.sort(proc(a, b: GitTreeEntry): int = gitTreeEntryCmp(a.mode, a.name, b.mode, b.name))
  let body = serializeTreeRecipe(entries, isSha1Key(oid))
  var parsed: seq[GitTreeEntry]
  var err: string
  pos <= endPos and gitObjectKey("tree", body, isSha1Key(oid)).digest == oid and
    parseGitTreeBody(body, parsed, err, isSha1Key(oid))

# ---------------------------------------------------------------------------
# 4. `cells.slab` & `pack_delta.<seg>.slab` Zero-Copy `mmap` & `pread` Readers
# ---------------------------------------------------------------------------

proc mmapReadCellsFileRange(cellsPath: string, startCellIdx: int, cellCount: int): seq[RoCaosCell] =
  if cellCount <= 0 or startCellIdx < 0 or not fileExists(cellsPath):
    return @[]
  let info = getFileInfo(cellsPath)
  let totalAvail = int(info.size div CellBytes)
  if startCellIdx >= totalAvail:
    return @[]
  let countToRead = min(cellCount, totalAvail - startCellIdx)
  if countToRead <= 0:
    return @[]
  if startCellIdx == 0:
    var mf = memfiles.open(cellsPath, mode = fmRead, mappedSize = countToRead * CellBytes)
    defer: memfiles.close(mf)
    result = newSeq[RoCaosCell](countToRead)
    copyMem(addr result[0], mf.mem, countToRead * CellBytes)
  else:
    let fd = posix.open(cellsPath.cstring, O_RDONLY)
    if fd < 0:
      raiseOSError(osLastError(), "Failed to open cells.slab for tail pread")
    defer: discard posix.close(fd)
    let raw = preadExactFd(fd, int64(startCellIdx) * int64(CellBytes), countToRead * CellBytes)
    let actual = raw.len div CellBytes
    result = newSeq[RoCaosCell](actual)
    if actual > 0:
      copyMem(addr result[0], unsafeAddr raw[0], actual * CellBytes)

proc mmapReadCells*(ds: RoCaosDiskStore): seq[RoCaosCell] =
  ## Reads all committed `64-byte` cells from `cells.slab` via `std/memfiles` (`mmap`).
  let committedOnDisk = int(ds.cellsEndCount) - (ds.pendingCellsBytes.len div CellBytes)
  result = mmapReadCellsFileRange(ds.cellsPath, 0, committedOnDisk)
  let pendingCount = ds.pendingCellsBytes.len div CellBytes
  if pendingCount > 0:
    let base = result.len
    result.setLen(base + pendingCount)
    for idx in 0 ..< pendingCount:
      for j in 0 ..< CellBytes:
        result[base + idx][j] = char(ds.pendingCellsBytes[idx * CellBytes + j])

proc preadCellAt*(ds: RoCaosDiskStore, cellIdx: uint64): RoCaosCell =
  let byteOff = int64(cellIdx) * int64(CellBytes)
  let diskBytes = int64(ds.cellsEndCount) * int64(CellBytes) - int64(ds.pendingCellsBytes.len)
  if byteOff >= diskBytes:
    let rel = int(byteOff - diskBytes)
    doAssert rel >= 0 and rel + CellBytes <= ds.pendingCellsBytes.len
    for j in 0 ..< CellBytes:
      result[j] = char(ds.pendingCellsBytes[rel + j])
    return
  var off = 0
  while off < CellBytes:
    let rc = posix.pread(ds.cellsFd, addr result[off], CellBytes - off, Off(byteOff + off))
    if rc < 0:
      if errno == EINTR: continue
      raiseOSError(osLastError(), "preadCellAt failed")
    if rc == 0:
      raise newException(IOError, "Unexpected EOF in preadCellAt")
    off += rc

proc preadCellSpan*(ds: RoCaosDiskStore, startIdx: uint64, count: uint16,
                    outCells: var seq[RoCaosCell]): bool =
  if count == 0'u16 or startIdx + uint64(count) > ds.cellsEndCount:
    return false
  outCells = newSeq[RoCaosCell](int(count))
  for i in 0 ..< int(count):
    outCells[i] = ds.preadCellAt(startIdx + uint64(i))
  true

proc preadSegmentBytes(ds: RoCaosDiskStore, segId: uint32, offset: uint64,
                       length: int, outBytes: var seq[byte]): bool =
  if length < 0 or segId notin ds.segments:
    return false
  let seg = ds.segments[segId]
  if seg.unlinked or offset + uint64(length) > seg.queuedEndOffset:
    return false
  if length == 0:
    outBytes = @[]
    return true
  if offset + uint64(length) <= seg.committedBytes:
    if seg.fd < 0:
      return false
    outBytes = preadExactFd(seg.fd, int64(offset), length)
    return outBytes.len == length
  if offset >= seg.committedBytes:
    let rel = int(offset - seg.committedBytes)
    if rel < 0 or rel + length > seg.pendingBytes.len:
      return false
    outBytes = newSeq[byte](length)
    for i in 0 ..< length:
      outBytes[i] = seg.pendingBytes[rel + i]
    return true
  # Boundary-crossing read (head on disk, tail in pendingBytes)
  let diskPart = int(seg.committedBytes - offset)
  let memPart = length - diskPart
  if seg.fd < 0 or memPart > seg.pendingBytes.len:
    return false
  let head = preadExactFd(seg.fd, int64(offset), diskPart)
  if head.len != diskPart:
    return false
  outBytes = newSeq[byte](length)
  for i in 0 ..< diskPart:
    outBytes[i] = head[i]
  for i in 0 ..< memPart:
    outBytes[diskPart + i] = seg.pendingBytes[i]
  true

const
  MaxDeltaBaseCacheEntries = 256
  MaxDeltaBaseCacheBytes = 8 * 1024 * 1024
  MaxSingleDeltaBaseCacheBytes = 1024 * 1024

proc clearDeltaBaseCache(ds: RoCaosDiskStore) =
  ds.deltaBaseCache.clear()
  ds.deltaBaseOrder.setLen(0)
  ds.deltaBaseOrderHead = 0
  ds.deltaBaseBytes = 0

proc putDeltaBaseCache(ds: RoCaosDiskStore, oid: Digest256, body: seq[byte]) =
  if body.len > MaxSingleDeltaBaseCacheBytes or oid in ds.deltaBaseCache:
    return
  while ds.deltaBaseOrderHead < ds.deltaBaseOrder.len and
        (ds.deltaBaseCache.len >= MaxDeltaBaseCacheEntries or
         ds.deltaBaseBytes + body.len > MaxDeltaBaseCacheBytes):
    let victim = ds.deltaBaseOrder[ds.deltaBaseOrderHead]
    inc ds.deltaBaseOrderHead
    if victim in ds.deltaBaseCache:
      ds.deltaBaseBytes -= ds.deltaBaseCache[victim].len
      ds.deltaBaseCache.del(victim)
  if ds.deltaBaseOrderHead > 512 and ds.deltaBaseOrderHead * 2 >= ds.deltaBaseOrder.len:
    ds.deltaBaseOrder = ds.deltaBaseOrder[ds.deltaBaseOrderHead .. ^1]
    ds.deltaBaseOrderHead = 0
  ds.deltaBaseCache[oid] = body
  ds.deltaBaseOrder.add(oid)
  ds.deltaBaseBytes += body.len

func readPackLen*(rec: openArray[byte], at: int): int =
  ## Big-endian length field of an `RPK1` header (`5` = uncompressed, `9` = payload).
  var pos = at
  var v: uint32
  if not readU32BE(rec, pos, v):
    return int.high
  int(v)

func verifyPackRecordBytes*(rec: openArray[byte], expectedOid: Digest256,
                            outKind: var uint8, outPayload: var seq[byte]): bool =
  ## Checks magic, kind, lengths, oid and tag of exactly one whole `RPK1` record.
  if rec.len < PackMinRecordBytes or rec[0] != byte(ord('R')) or rec[1] != byte(ord('P')) or
     rec[2] != byte(ord('K')) or rec[3] != byte(ord('1')):
    return false
  let kind = rec[4]
  if kind notin PackKinds:
    return false
  let uncompLen = readPackLen(rec, 5)
  let payLen = readPackLen(rec, 9)
  if uncompLen > MaxSlabPayloadBytes or payLen > MaxSlabPayloadBytes or
     PackHeaderBytes + payLen + RecordTagBytes != rec.len:
    return false
  var pos = 13
  var recOid: Digest256
  if not readBytesFixed[32](rec, pos, recOid):
    return false
  if not isZeroDigest(expectedOid) and recOid != expectedOid:
    return false
  let expectedTag = computeTag16(rec.toOpenArray(0, PackHeaderBytes + payLen - 1))
  var gotTag: array[16, byte]
  var tagPos = PackHeaderBytes + payLen
  if not readBytesFixed[16](rec, tagPos, gotTag) or gotTag != expectedTag:
    return false
  outKind = kind
  outPayload = newSeq[byte](payLen)
  if payLen > 0:
    copyMem(addr outPayload[0], unsafeAddr rec[PackHeaderBytes], payLen)
  true

proc preadVerifiedPackRecord*(ds: RoCaosDiskStore, segId: uint32, offset: uint64,
                              expectedOid: Digest256,
                              outKind: var uint8,
                              outPayload: var seq[byte],
                              outFullRecBytes: var seq[byte],
                              hintRecBytes: int = 0): bool =
  var totalLen = hintRecBytes
  if totalLen < PackMinRecordBytes:
    var hdr: seq[byte]
    if not ds.preadSegmentBytes(segId, offset, PackHeaderBytes, hdr) or hdr.len != PackHeaderBytes:
      return false
    let payLen = readPackLen(hdr, 9)
    if payLen > MaxSlabPayloadBytes:
      return false
    totalLen = PackHeaderBytes + payLen + RecordTagBytes
  ds.preadSegmentBytes(segId, offset, totalLen, outFullRecBytes) and
    verifyPackRecordBytes(outFullRecBytes, expectedOid, outKind, outPayload)

func decodePackPayload*(kind: uint8, uncompressedLen: int, payload: seq[byte],
                       outBytes: var seq[byte]): bool =
  ## Removes the zlib layer. The result is the object body, or delta bytecode for delta kinds.
  if (kind and PackFlagZlib) == 0'u8:
    outBytes = payload
    return true
  let delta = isDeltaKind(kind)
  let maxLen = if delta: uncompressedLen + 64 else: uncompressedLen
  zlibDecompress(payload, maxLen, outBytes) and (delta or outBytes.len == uncompressedLen)

proc readPackContentWithKind(ds: RoCaosDiskStore, segId: uint32, offset: uint64, oid: Digest256,
                             outKind: var uint8, outBytes: var seq[byte],
                             depth: int = 0): bool =
  ## Full object body of the record at `(segId, offset)`, following its physical delta bases.
  if depth > MaxGitDeltaChainDepth:
    return false
  if depth >= 1 and oid in ds.deltaBaseCache:
    outKind = if oid in ds.packObjectLocs: ds.packObjectLocs[oid].rpkKind else: PackKindFullBase
    outBytes = ds.deltaBaseCache[oid]
    return true
  let hint =
    if oid in ds.packObjectLocs and ds.packObjectLocs[oid].segId == segId and
       ds.packObjectLocs[oid].offset == offset:
      ds.packObjectLocs[oid].recBytes
    else:
      0
  var kind: uint8
  var payload, fullRec: seq[byte]
  if not ds.preadVerifiedPackRecord(segId, offset, oid, kind, payload, fullRec, hint):
    return false
  outKind = kind
  var pos = 5
  var uncompU32: uint32
  if not readU32BE(fullRec, pos, uncompU32):
    return false
  var decoded: seq[byte]
  if not decodePackPayload(kind, int(uncompU32), payload, decoded):
    return false
  if not isDeltaKind(kind):
    outBytes = decoded
    if depth >= 1:
      ds.putDeltaBaseCache(oid, outBytes)
    return true
  var baseOid: Digest256
  for i in 0 ..< 32: baseOid[i] = fullRec[PackHeaderBytes - 32 + i]
  var baseBytes: seq[byte]
  if baseOid in ds.packObjectLocs:
    let meta = ds.packObjectLocs[baseOid]
    if fullKindOf(meta.rpkKind) != fullKindOf(kind) or isSha1Key(baseOid) != isSha1Key(oid):
      return false
    var baseKind: uint8
    if not ds.readPackContentWithKind(meta.segId, meta.offset, baseOid, baseKind, baseBytes, depth + 1):
      return false
  elif not ds.store.resolveGitBlobBytes(baseOid, baseBytes): ## cell-backed base
    return false
  if not (applyGitDelta(baseBytes, decoded, outBytes, MaxSlabPayloadBytes) and
          outBytes.len == int(uncompU32)):
    return false
  if depth >= 1:
    ds.putDeltaBaseCache(oid, outBytes)
  true

proc readPackContent(ds: RoCaosDiskStore, segId: uint32, offset: uint64, oid: Digest256,
                     outBytes: var seq[byte], depth: int = 0): bool =
  var ignoredKind: uint8
  ds.readPackContentWithKind(segId, offset, oid, ignoredKind, outBytes, depth)

proc attachLazyLoaders(ds: RoCaosDiskStore) =
  let weakDs = ds
  ds.store.packPayloadLoader = proc(segId: uint32, offset: uint64, expectedOid: Digest256,
                                    wantDelta: bool, outKind: var uint8,
                                    outBytes: var seq[byte]): bool =
    if wantDelta:
      let hint =
        if expectedOid in weakDs.packObjectLocs and
           weakDs.packObjectLocs[expectedOid].segId == segId and
           weakDs.packObjectLocs[expectedOid].offset == offset:
          weakDs.packObjectLocs[expectedOid].recBytes
        else:
          0
      var fullRec, payload: seq[byte]
      if not weakDs.preadVerifiedPackRecord(segId, offset, expectedOid, outKind, payload, fullRec, hint):
        return false
      if outKind == PackKindRefDelta:
        outBytes = payload
        return true
    weakDs.readPackContentWithKind(segId, offset, expectedOid, outKind, outBytes)

  ds.store.cellSpanLoader = proc(startIdx: uint64, count: uint16,
                                 outCells: var seq[RoCaosCell]): bool =
    weakDs.preadCellSpan(startIdx, count, outCells)

# ---------------------------------------------------------------------------
# 5. Strict Ordered `ext4` Flush & Dependency-Closure Audits
# ---------------------------------------------------------------------------

proc flushDirtyTouchesToWal(ds: RoCaosDiskStore)
proc writePendingWalFrames(ds: RoCaosDiskStore)
proc rollWalSegment(ds: RoCaosDiskStore)

proc raiseDiskInvariant(msg: string) {.noinline.} =
  raise newException(IOError, msg)

proc checkDiskInvariant(cond: bool, msg: string) {.inline.} =
  if not cond:
    raiseDiskInvariant(msg)

proc raiseDiskCorruption(msg: string) {.noinline.} =
  raise newException(RoCaosCorruptionError, msg)

proc checkNoDiskCorruption(cond: bool, msg: string) {.inline.} =
  if not cond:
    raiseDiskCorruption(msg)

proc syncOrdered*(ds: RoCaosDiskStore) =
  ## Enforces the strict `ext4` ordered crash-closure barrier across rolling slab segments:
  ##   1. Write & `posix.fsync` every dirty `pack_delta.<seg>.slab` segment FIRST,
  ##   2. Write & `posix.fsync` `cells.slab` SECOND,
  ##   3. Write & `posix.fsync` `handles.wal` THIRD (LAST, including queued `P3` touch epochs).
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.flushDirtyTouchesToWal()
  var dirtySegIds: seq[uint32]
  for segId, seg in ds.segments:
    if (not seg.unlinked) and seg.pendingBytes.len > 0:
      dirtySegIds.add(segId)
  dirtySegIds.sort()
  for segId in dirtySegIds:
    var seg = ds.segments[segId]
    writeAllFd(seg.fd, seg.pendingBytes)
    seg.committedBytes += uint64(seg.pendingBytes.len)
    seg.pendingBytes.setLen(0)
    ds.segments[segId] = seg
    fsyncChecked(seg.fd)
    inc ds.fsyncCountPack

  if ds.pendingCellsBytes.len > 0:
    writeAllFd(ds.cellsFd, ds.pendingCellsBytes)
    ds.pendingCellsBytes.setLen(0)
    fsyncChecked(ds.cellsFd)
    inc ds.fsyncCountCells

  if ds.pendingWalBytes.len > 0:
    ds.writePendingWalFrames()

proc totalFsyncCalls*(ds: RoCaosDiskStore): int {.inline.} =
  ds.fsyncCountPack + ds.fsyncCountCells + ds.fsyncCountWal + ds.fsyncCountSnap

proc verifySegmentAccounting*(ds: RoCaosDiskStore) =
  ## The physical record table, the location aliases held by the object index, and the
  ## per-segment live counters that decide what may be unlinked must agree. Part of the full
  ## audit, not of open: stores written by earlier builds may over-count (which only keeps a
  ## segment alive) and have to stay readable.
  let st = ds.store
  var counts = initCountTable[uint32]()
  var byteCounts = initCountTable[uint32]()
  for oid, meta in ds.packObjectLocs:
    checkDiskInvariant(meta.segId in ds.segments and not ds.segments[meta.segId].unlinked,
                       "Physical record references missing/unlinked segment " & oidHex(oid))
    checkDiskInvariant(ds.packBlobLocs.getOrDefault(oid) == (meta.segId, meta.offset),
                       "Physical record location aliases disagree")
    counts.inc(meta.segId)
    byteCounts.inc(meta.segId, meta.recBytes)
    if oid in st.gitObjects256 and st.gitObjects256[oid].lifecycle != olcReclaimed:
      let grec = st.gitObjects256[oid]
      # A cell-backed blob need not name its record; a tree or commit must.
      checkDiskInvariant(
        (grec.kind == gokBlob and not grec.hasDiskLoc) or
        (grec.hasDiskLoc and grec.diskSegId == meta.segId and grec.diskRecOffset == meta.offset),
        "Git object location alias disagrees: " & oidHex(oid))
    if oid in st.packBlobs and st.packBlobs[oid].lifecycle != olcReclaimed and
       not st.packBlobs[oid].storedInCellSlabs:
      let brec = st.packBlobs[oid]
      checkDiskInvariant(brec.hasDiskLoc and brec.diskSegId == meta.segId and
                         brec.diskRecOffset == meta.offset, "Pack blob location alias disagrees")
  for sid, seg in ds.segments:
    checkDiskInvariant(seg.nonReclaimedRecordCount == counts.getOrDefault(sid) and
                       seg.nonReclaimedRecordBytes == int64(byteCounts.getOrDefault(sid)),
                       "Segment live-record accounting disagrees with physical record table: " & $sid)
proc verifyDiskStoreClosure*(ds: RoCaosDiskStore) =
  ## Verifies 100% dependency closure across `gitRefs256`, `gitObjects256`, `packBlobs`,
  ## `objects`, `segments`, and `handles`. Raises catchable `IOError` on any on-disk corruption.
  let st = ds.store
  for oid, brec in st.packBlobs.mpairs:
    if brec.lifecycle != olcReclaimed:
      if brec.kind == pskGitDelta:
        checkDiskInvariant(
          brec.baseBlobOid in st.packBlobs and
          st.packBlobs[brec.baseBlobOid].lifecycle != olcReclaimed,
          "Delta blob points to missing/reclaimed base blob!"
        )
        var cur = oid
        var hops = 0
        while cur in st.packBlobs and st.packBlobs[cur].kind == pskGitDelta:
          inc hops
          checkDiskInvariant(hops <= MaxGitDeltaChainDepth, "Delta chain exceeds MaxGitDeltaChainDepth")
          cur = st.packBlobs[cur].baseBlobOid
        checkDiskInvariant(
          cur in st.packBlobs and st.packBlobs[cur].lifecycle != olcReclaimed,
          "Delta chain terminates at missing/reclaimed base"
        )

      if brec.hasDiskLoc:
        checkDiskInvariant(
          brec.diskSegId in ds.segments and (not ds.segments[brec.diskSegId].unlinked),
          "PackBlob references missing or unlinked segment " & $brec.diskSegId
        )
        checkDiskInvariant(
          brec.diskRecOffset + uint64(PackMinRecordBytes) <= ds.segments[brec.diskSegId].queuedEndOffset,
          "PackBlob offset out of bounds in segment " & $brec.diskSegId
        )
      elif brec.storedInCellSlabs:
        var hasLiveCarrier = false
        for cc in brec.carrierCells:
          if cc in st.objects and st.objects[cc].lifecycle != olcReclaimed:
            hasLiveCarrier = true
            break
        checkDiskInvariant(hasLiveCarrier, "Cell-backed blob missing non-reclaimed carrier cell")

      if brec.payloadLoaded:
        var checkChainLoaded = true
        var cur = oid
        while cur in st.packBlobs:
          if not st.packBlobs[cur].payloadLoaded:
            checkChainLoaded = false
            break
          if st.packBlobs[cur].kind == pskFullBaseBlob:
            break
          cur = st.packBlobs[cur].baseBlobOid
        if checkChainLoaded:
          let uncompExpected = brec.uncompressedLen
          var resolved: seq[byte]
          checkDiskInvariant(
            st.resolveGitBlobBytes(oid, resolved),
            "Dangling or unresolvable Git delta base for blob " & oidHex(oid)
          )
          checkDiskInvariant(
            resolved.len == uncompExpected,
            "Resolved blob length mismatch for " & oidHex(oid)
          )
          checkDiskInvariant(
            gitObjectKey("blob", resolved, isSha1Key(oid)).digest == oid,
            "Resolved blob hash mismatch for " & oidHex(oid)
          )

  for oid, meta in ds.packObjectLocs:
    if isDeltaKind(meta.rpkKind):
      checkDiskInvariant(
        meta.baseOid in ds.packObjectLocs or
        (meta.rpkKind == PackKindRefDelta and meta.baseOid in st.packBlobs),
        "Delta record lost its base record: " & oidHex(oid)
      )

  for oid, grec in st.gitObjects256.mpairs:
    if grec.lifecycle != olcReclaimed:
      if grec.hasDiskLoc:
        checkDiskInvariant(
          grec.diskSegId in ds.segments and (not ds.segments[grec.diskSegId].unlinked),
          "GitObject256 references missing/unlinked segment " & $grec.diskSegId
        )
        checkDiskInvariant(
          grec.diskRecOffset + uint64(PackMinRecordBytes) <= ds.segments[grec.diskSegId].queuedEndOffset,
          "GitObject256 offset out of segment bounds"
        )
      if grec.isTreeRecipe:
        checkDiskInvariant(grec.kind == gokTree and not grec.hasDiskLoc and
          st.ensureGitObjectContentLoaded(oid), "Invalid historical tree recipe " & oidHex(oid))
      case grec.kind
      of gokBlob:
        checkDiskInvariant(
          oid in st.packBlobs and st.packBlobs[oid].lifecycle != olcReclaimed,
          "Blob GitObject256 missing backing PackBlobRecord"
        )
      of gokTree:
        for te in grec.treeEntries:
          if te.mode == "160000":
            if te.childOid in st.gitObjects256 and st.gitObjects256[te.childOid].lifecycle != olcReclaimed:
              checkDiskInvariant(
                st.gitObjects256[te.childOid].kind == gokCommit,
                "160000 gitlink targets non-commit object"
              )
          elif te.mode == "40000":
            checkDiskInvariant(
              te.childOid in st.gitObjects256 and
              st.gitObjects256[te.childOid].lifecycle != olcReclaimed and
              st.gitObjects256[te.childOid].kind == gokTree,
              "Tree 40000 entry targets missing or non-tree object"
            )
          else:
            checkDiskInvariant(
              te.childOid in st.gitObjects256 and
              st.gitObjects256[te.childOid].lifecycle != olcReclaimed and
              st.gitObjects256[te.childOid].kind == gokBlob,
              "Tree file entry targets missing or non-blob object"
            )
      of gokCommit:
        checkDiskInvariant(
          grec.commitTreeOid in st.gitObjects256 and
          st.gitObjects256[grec.commitTreeOid].lifecycle != olcReclaimed and
          st.gitObjects256[grec.commitTreeOid].kind == gokTree,
          "Commit targets missing or non-tree root"
        )
        for p in grec.commitParents:
          if st.historyShallow and
             (p notin st.gitObjects256 or st.gitObjects256[p].lifecycle == olcReclaimed):
            continue ## shallow boundary
          checkDiskInvariant(
            p in st.gitObjects256 and
            st.gitObjects256[p].lifecycle != olcReclaimed and
            st.gitObjects256[p].kind == gokCommit,
            "Commit targets missing or non-commit parent"
          )

  for refName, refOid in st.gitRefs256.mpairs:
    checkDiskInvariant(
      refOid in st.gitObjects256 and st.gitObjects256[refOid].lifecycle == olcLive,
      "Pinned Git ref '" & refName & "' points to non-live object " & oidHex(refOid)
    )

  for c, orec in st.objects.mpairs:
    if orec.lifecycle != olcReclaimed:
      if orec.hasDiskCellSpan:
        checkDiskInvariant(
          orec.diskCellCount >= 1'u16 and
          orec.diskCellStartIdx + uint64(orec.diskCellCount) <= ds.cellsEndCount,
          "CanonicalObjectRecord diskCellSpan out of bounds"
        )
      if orec.cellsLoaded:
        checkDiskInvariant(orec.rawCells.len >= 1, "Live/tombstoned object missing rawCells")
        let info = inspectCell(orec.rawCells[0])
        checkDiskInvariant(
          info.validAlphabet and info.integrityOk and info.c == c,
          "Unverified cell detected in store.objects!"
        )

  for hid, h in st.handles.mpairs:
    for path, ent in h.entries.mpairs:
      checkDiskInvariant(ent.canonical in st.objects, "Handle " & hid & " entry missing canonical object: " & path)
      checkDiskInvariant(
        st.objects[ent.canonical].lifecycle == olcLive and
        st.objects[ent.canonical].refCount >= 1,
        "Handle " & hid & " entry points to non-live canonical object: " & path
      )
      if not ds.lastRecovery.usedIndexSnapshot:
        let cInfo = inspectCell(ent.cell)
        checkDiskInvariant(
          cInfo.validAlphabet and cInfo.integrityOk and cInfo.c == ent.canonical,
          "Unverified cell on handle " & hid
        )
      if ent.hasGitBlob:
        checkDiskInvariant(ent.gitBlobOid in st.packBlobs, "Handle entry missing packBlob")
        checkDiskInvariant(
          st.packBlobs[ent.gitBlobOid].lifecycle == olcLive and
          st.packBlobs[ent.gitBlobOid].refCount >= 1,
          "Handle " & hid & " entry points to non-live packBlob: " & path
        )
        checkDiskInvariant(
          ent.gitBlobOid in st.gitObjects256 and
          st.gitObjects256[ent.gitBlobOid].lifecycle == olcLive,
          "Handle " & hid & " entry points to non-live gitObjects256: " & path
        )

    # Verify Two-Gear algebraic ring closure (both sealed AND mid-epoch with pendingDiffs!)
    var checkSolid = h.solidRing
    if h.pendingDiffs.len > 0:
      var netDiffs: seq[RingDiffItem]
      for key, pd in h.pendingDiffs:
        if pd.hadAtLastSeal and pd.hasNow:
          if pd.digestAtLastSeal != pd.digestNow:
            netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
            netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
        elif pd.hadAtLastSeal and not pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
        elif (not pd.hadAtLastSeal) and pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
      applyNetDiffsToSolid(checkSolid, netDiffs)
    checkDiskInvariant(
      projectSolidToLiquid(checkSolid).lanes == h.liquidRing.lanes,
      "Two-Gear ring projection mismatch after recovery on handle " & hid
    )

  proc verifyWorkspaceStateClosure(label: string, wsSt: LtWorkspaceState) =
    checkDiskInvariant(wsSt != nil, "Nil LtWorkspaceState on " & label)
    if wsSt.stepIdValid:
      checkDiskInvariant(
        wsSt.cachedStepId == ltHashStepId(wsSt.ltHash),
        "Cached stepId mismatch on " & label
      )
    var mDepth = 0
    var dErr: string
    checkDiskInvariant(
      st.checkSnapshotMountClosureAndDepth(wsSt, mDepth, dErr),
      "Workspace mount closure failure on " & label & ": " & dErr
    )
    for path, leaf in wsSt.leaves:
      checkDiskInvariant(
        isValidCanonicalGitPath(path) and isValidLeafMode(leaf.mode) and
        isSha1Key(leaf.oid) == wsSt.sha1Namespace,
        "Invalid leaf metadata on " & label & ": " & path
      )
      if leaf.mode == "160000":
        if leaf.oid in st.gitObjects256 and st.gitObjects256[leaf.oid].lifecycle != olcReclaimed:
          checkDiskInvariant(
            st.gitObjects256[leaf.oid].kind == gokCommit,
            "Workspace 160000 gitlink targets non-commit object on " & label
          )
      else:
        checkDiskInvariant(
          leaf.oid in st.gitObjects256 and
          st.gitObjects256[leaf.oid].lifecycle == olcLive and
          st.gitObjects256[leaf.oid].kind == gokBlob,
          "Workspace " & label & " leaf '" & path & "' points to non-live blob " & oidHex(leaf.oid)
        )
    for mPrefix, mVal in wsSt.mounts:
      checkDiskInvariant(
        isValidCanonicalGitPath(mPrefix) and mVal.childStepId in st.pinnedMountSnapshots and
        st.pinnedMountSnapshots[mVal.childStepId].sha1Namespace == wsSt.sha1Namespace,
        "Workspace " & label & " mount '" & mPrefix & "' references missing/mismatched snapshot"
      )

  for wid, ws in st.workspaces.mpairs:
    checkDiskInvariant(isValidWorkspaceId(wid) and ws != nil and ws.workspaceId == wid,
                       "Invalid workspace record key: " & wid)
    verifyWorkspaceStateClosure("workspace:" & wid, ws.state)

  let reachableSnaps = st.collectReachablePinnedMountSnapshots(includeLiveFrozenWorkspaces = true)
  for sid in reachableSnaps:
    checkDiskInvariant(sid in st.pinnedMountSnapshots,
                       "Missing reachable pinnedMountSnapshot " & digestToHex(sid))
    let snap = st.pinnedMountSnapshots[sid]
    checkDiskInvariant(snap.frozen and snap.stepId() == sid,
                       "Pinned mount snapshot stepId/frozen invariant broken for " & digestToHex(sid))
    verifyWorkspaceStateClosure("pinnedSnap:" & digestToHex(sid), snap)

proc verifyCleanSnapshotFastClosure(ds: RoCaosDiskStore) =
  ## Fast `O(|handles| + |refs| + |segments|)` invariant verification for an authenticated
  ## `RIS1` snapshot reopen with `0` post-snapshot tail mutations.
  let st = ds.store
  checkDiskInvariant(
    ds.activeSegId in ds.segments and (not ds.segments[ds.activeSegId].unlinked),
    "Active segment missing or marked unlinked in snapshot"
  )
  for refName, refOid in st.gitRefs256.mpairs:
    checkDiskInvariant(
      refOid in st.gitObjects256 and st.gitObjects256[refOid].lifecycle == olcLive,
      "Pinned Git ref '" & refName & "' points to non-live object"
    )
  for hid, h in st.handles.mpairs:
    var checkSolid = h.solidRing
    if h.pendingDiffs.len > 0:
      var netDiffs: seq[RingDiffItem]
      for key, pd in h.pendingDiffs.mpairs:
        if pd.hadAtLastSeal and pd.hasNow:
          if pd.digestAtLastSeal != pd.digestNow:
            netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
            netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
        elif pd.hadAtLastSeal and not pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
        elif (not pd.hadAtLastSeal) and pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
      applyNetDiffsToSolid(checkSolid, netDiffs)
    checkDiskInvariant(
      projectSolidToLiquid(checkSolid).lanes == h.liquidRing.lanes,
      "Two-Gear ring projection mismatch on snapshot reopen for handle " & hid
    )

proc verifyFullDiskContents*(ds: RoCaosDiskStore) =
  ## Deep `caosd doctor`-style full-byte disk audit: reads & verifies every on-disk `RPK1` tag,
  ## every `64-byte` cell in `cells.slab`, every `256-bit` Git object SHA-256 (`blob`, `tree`,
  ## `commit`), every delta chain, and full dependency/ring closure.
  ds.verifySegmentAccounting()
  let st = ds.store
  for oid, meta in ds.packObjectLocs:
    var rpkKind: uint8
    var payload, fullRec: seq[byte]
    checkDiskInvariant(
      ds.preadVerifiedPackRecord(meta.segId, meta.offset, oid, rpkKind, payload, fullRec),
      "Corrupted on-disk RPK1 record for " & oidHex(oid)
    )
    checkDiskInvariant(fullRec.len == meta.recBytes, "RPK1 record byte length mismatch")

  var cellKeys: seq[CanonicalC32]
  for c, orec in st.objects:
    if orec.lifecycle != olcReclaimed:
      cellKeys.add(c)
  for c in cellKeys:
    checkDiskInvariant(st.ensureCanonicalCellsLoaded(c), "Failed to load canonical cells from cells.slab")

  var gitKeys: seq[Digest256]
  for oid, grec in st.gitObjects256:
    if grec.lifecycle != olcReclaimed:
      gitKeys.add(oid)
  for oid in gitKeys:
    let got = st.getGitObject256InMemory(oid, allowTombstoned = true, countTouch = false)
    checkDiskInvariant(got.ok, "Full 256-bit Git SHA-256 verification failed for " & oidHex(oid))

  for _, h in st.handles:
    for _, ent in h.entries:
      let cInfo = inspectCell(ent.cell)
      checkDiskInvariant(
        cInfo.validAlphabet and cInfo.integrityOk and cInfo.c == ent.canonical,
        "Unverified handle cell during full disk audit"
      )

  ds.verifyDiskStoreClosure()

# ---------------------------------------------------------------------------
# 6. `index.snap` (`RIS1`) Atomic Snapshot Serializer & Fast-Startup Deserializer
# ---------------------------------------------------------------------------

proc encodeIndexSnapshotImage(ds: RoCaosDiskStore, lastWalTag16: array[16, byte]): seq[byte] =
  let st = ds.store
  result = newSeqOfCap[byte](4096 + st.gitObjects256.len * 128)
  for ch in IndexSnapshotMagic:
    result.add(byte(ord(ch)))
  var recipeIds: seq[Digest256]
  for oid, grec in st.gitObjects256:
    if grec.isTreeRecipe and grec.lifecycle != olcReclaimed: recipeIds.add(oid)
  recipeIds.sort(proc(a, b: Digest256): int = cmp(oidHex(a), oidHex(b)))
  result.putU32BE(if st.historyShallow: IndexSnapshotVersionHorizon
                  else: IndexSnapshotVersionSegmentedWal)
  result.putU64BE(ds.walEndOffset)
  result.putU64BE(ds.cellsEndCount)
  result.putI64BE(ds.maxSegmentBytes)
  result.putU32BE(ds.activeSegId)
  result.putI32BE(int32(ds.segmentsUnlinkedTotal))
  for b in lastWalTag16:
    result.add(b)
  result.putU32BE(ds.walSegId)
  if st.historyShallow:
    result.putI32BE(int32(st.commitHorizonDepth))

  # Store configuration & statistics
  result.add(uint8(ord(st.ringKind)))
  result.putI32BE(int32(st.graceEpochs))
  result.putI32BE(int32(st.currentEpoch))
  result.putI64BE(int64(st.stats.packetsIngested))
  result.putI64BE(int64(st.stats.wirePayloadBytesIngested))
  result.putI64BE(int64(st.stats.cellsAppendedToSlabs))
  result.putI64BE(int64(st.stats.pagesAllocated))
  result.putI64BE(int64(st.stats.packSlabEntriesAppended))
  result.putI64BE(int64(st.stats.packSlabBytesAppended))
  result.putI64BE(int64(st.stats.packSlabLiveBytes))
  result.putI64BE(int64(st.stats.singlePacketGitDeltasApplied))
  result.putI64BE(int64(st.stats.packSlabGitDeltasApplied))
  result.putI64BE(int64(st.stats.uniqueCanonicalObjects))
  result.putI64BE(int64(st.stats.canonicalDedupHits))
  result.putI64BE(int64(st.stats.reducerHijacksRejected))
  result.putI64BE(int64(st.stats.corruptedCellsIsolated))
  result.putI64BE(int64(st.stats.sealsEmitted))
  result.putI64BE(int64(st.stats.conflictsEmitted))
  result.putI64BE(int64(st.stats.tombstonedObjects))
  result.putI64BE(int64(st.stats.revivedObjects))
  result.putI64BE(int64(st.stats.reclaimedObjects))

  # Section 1: Segment Table
  var segIds: seq[uint32]
  for sid in ds.segments.keys: segIds.add(sid)
  segIds.sort()
  result.putU32BE(uint32(segIds.len))
  for sid in segIds:
    let seg = ds.segments[sid]
    result.putU32BE(seg.segId)
    result.putU64BE(seg.committedBytes)
    var sflags = 0'u8
    if seg.sealed:   sflags = sflags or 0x01'u8
    if seg.unlinked: sflags = sflags or 0x02'u8
    result.add(sflags)
    result.putI32BE(int32(seg.nonReclaimedRecordCount))
    result.putI64BE(seg.nonReclaimedRecordBytes)

  # Section 2: Canonical Cell Objects (`store.objects` + `canonicalCellSpans`), assigning `0 ..< objCount` indices
  var objIdxMap = initTable[CanonicalC32, uint32](max(16, st.objects.len * 2))
  var curObjIdx = 0'u32
  result.putU32BE(uint32(st.objects.len))
  for c, orec in st.objects.mpairs:
    objIdxMap[c] = curObjIdx
    inc curObjIdx
    result.putBytes32(c)
    result.add(uint8(ord(orec.lifecycle)))
    result.putI32BE(int32(orec.refCount))
    result.putI32BE(int32(orec.createdEpoch))
    result.putI32BE(int32(orec.tombstonedEpoch))
    result.putBytes32(orec.invariantDigest)
    var hasSpan = false
    var spanStart = 0'u64
    var spanCount = 0'u16
    if c in ds.canonicalCellSpans:
      hasSpan = true
      spanStart = ds.canonicalCellSpans[c].startIdx
      spanCount = ds.canonicalCellSpans[c].count
    elif orec.hasDiskCellSpan:
      hasSpan = true
      spanStart = orec.diskCellStartIdx
      spanCount = orec.diskCellCount
    if hasSpan:
      result.add(1'u8)
      result.putU64BE(spanStart)
      result.putU16BE(spanCount)
      if orec.invariantBytes.len == 32 and spanCount == 1'u16:
        result.add(1'u8)
        for b in orec.invariantBytes: result.add(b)
      else:
        result.add(0'u8)
    else:
      result.add(0'u8)
      if orec.lifecycle != olcReclaimed and orec.cellsLoaded:
        result.putU16BE(uint16(orec.rawCells.len))
        for cell in orec.rawCells: result.putCell64(cell)
        result.putU32BE(uint32(orec.invariantBytes.len))
        for b in orec.invariantBytes: result.add(b)
      else:
        result.putU16BE(0'u16)
        result.putU32BE(0'u32)

  # Section 3: Pack Blobs (`store.packBlobs`), assigning `0 ..< pbCount` indices & embedding `packObjectLocs`
  var pbIdxMap = initTable[Digest256, uint32](max(16, st.packBlobs.len * 2))
  var curPbIdx = 0'u32
  result.putU32BE(uint32(st.packBlobs.len))
  for oid, brec in st.packBlobs.mpairs:
    pbIdxMap[oid] = curPbIdx
    inc curPbIdx
    result.putBytes32(oid)
    result.add(uint8(ord(brec.lifecycle)))
    result.add(uint8(ord(brec.kind)))
    result.putI32BE(int32(brec.refCount))
    result.putI32BE(int32(brec.createdEpoch))
    result.putI32BE(int32(brec.tombstonedEpoch))
    result.putI32BE(int32(brec.lastTouchedEpoch))
    result.putI32BE(int32(brec.chainDepth))
    result.putI32BE(int32(brec.uncompressedLen))
    result.add(if brec.storedInCellSlabs: 1'u8 else: 0'u8)
    result.putU16BE(uint16(brec.carrierCells.len))
    for cc in brec.carrierCells:
      result.putU32BE(objIdxMap[cc])
    result.putI32BE(int32(brec.packSlabEntryBytes))
    if brec.kind == pskGitDelta:
      result.putBytes32(brec.baseBlobOid)
      result.add(if brec.hasPinnedBaseCell: 1'u8 else: 0'u8)
      if brec.hasPinnedBaseCell:
        result.putU32BE(objIdxMap[brec.pinnedBaseCellC])
    if oid in ds.packObjectLocs and not brec.storedInCellSlabs:
      let meta = ds.packObjectLocs[oid]
      result.add(1'u8)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putI32BE(int32(meta.recBytes))
    else:
      result.add(0'u8)

  # Section 4: Non-`packBlobs` `256-Bit` Git Objects (`gokTree`, `gokCommit`)
  var nonPbGitCount = 0'u32
  for _, grec in st.gitObjects256.mpairs:
    if not grec.backedByPackBlobs:
      inc nonPbGitCount
  result.putU32BE(nonPbGitCount)
  for oid, grec in st.gitObjects256.mpairs:
    if grec.backedByPackBlobs:
      continue
    result.putBytes32(oid)
    result.add(uint8(ord(grec.kind)))
    result.add(uint8(ord(grec.lifecycle)))
    result.putI32BE(int32(grec.createdEpoch))
    result.putI32BE(int32(grec.tombstonedEpoch))
    result.putI32BE(int32(grec.lastTouchedEpoch))
    result.putI32BE(int32(grec.uncompressedLen))
    if oid in ds.packObjectLocs:
      let meta = ds.packObjectLocs[oid]
      result.add(1'u8)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putI32BE(int32(meta.recBytes))
    else:
      result.add(0'u8)

    if grec.lifecycle != olcReclaimed:
      case grec.kind
      of gokBlob:
        discard
      of gokTree:
        let listed = if grec.isTreeRecipe: 0 else: grec.treeEntries.len
        result.putU32BE(uint32(listed))
        for te in grec.treeEntries.toOpenArray(0, listed - 1):
          result.putString16(te.mode)
          result.putString16(te.name)
          result.putBytes32(te.childOid)
      of gokCommit:
        result.putBytes32(grec.commitTreeOid)
        result.putU16BE(uint16(grec.commitParents.len))
        for p in grec.commitParents:
          result.putBytes32(p)

  # Section 6: Pinned `256-Bit` Git Refs (`store.gitRefs256`)
  result.putU32BE(uint32(st.gitRefs256.len))
  for refName, targetOid in st.gitRefs256:
    result.putString16(refName)
    result.putBytes32(targetOid)

  # Section 7: Handles (`store.handles`)
  result.putU32BE(uint32(st.handles.len))
  for hid, h in st.handles:
    result.putString16(hid)
    result.add(uint8(ord(h.pinnedReducer)))
    result.putU32BE(h.ownerAcl)
    result.add(uint8(ord(h.ringKind)))
    for i in 0 ..< LiquidLanes:
      result.putU32BE(h.liquidRing.lanes[i])
    for i in 0 ..< SolidLanes:
      result.putU32BE(h.solidRing.lanes[i])
    result.putU64BE(h.logSl2.a)
    result.putU64BE(h.logSl2.b)
    result.putU64BE(h.logSl2.c)
    result.putU64BE(h.logSl2.d)
    result.putU64BE(h.nextLogSeq)
    result.add(if h.hasHeadCommit: 1'u8 else: 0'u8)
    result.putBytes32(h.headCommitC)
    result.putI32BE(int32(h.liquidOpsSinceSeal))
    result.putI32BE(int32(h.solidDiffsExpandedTotal))

    var sortedEntryKeys: seq[string]
    for path in h.entries.keys:
      sortedEntryKeys.add(path)
    if h.pinnedReducer == mrArgTreeCurry:
      sortedEntryKeys.sort()
    result.putU32BE(uint32(sortedEntryKeys.len))
    for path in sortedEntryKeys:
      let ent = h.entries[path]
      let sameDigestAsObj = (ent.payloadDigest == st.objects[ent.canonical].invariantDigest)
      var eflags = 0'u8
      if ent.hasGitBlob:  eflags = eflags or 0x01'u8
      if sameDigestAsObj: eflags = eflags or 0x02'u8
      result.putString16(path)
      for b in ent.argCoords: result.add(b)
      result.putCell64(ent.cell)
      result.putU32BE(objIdxMap[ent.canonical])
      result.add(eflags)
      if ent.hasGitBlob:
        result.putU32BE(pbIdxMap[ent.gitBlobOid])
      if not sameDigestAsObj:
        result.putBytes32(ent.payloadDigest)
      result.putU64BE(ent.hlcTick)

    result.putU32BE(uint32(h.pendingDiffs.len))
    for key, pd in h.pendingDiffs:
      result.putString16(key)
      var dflags = 0'u8
      if pd.hadAtLastSeal: dflags = dflags or 0x01'u8
      if pd.hasNow:        dflags = dflags or 0x02'u8
      result.add(dflags)
      result.putBytes32(pd.digestAtLastSeal)
      result.putBytes32(pd.digestNow)

    result.putU32BE(uint32(h.sealCells.len))
    for sc in h.sealCells:
      result.putCell64(sc)
    result.putU32BE(uint32(h.conflictCells.len))
    for cc in h.conflictCells:
      result.putCell64(cc)

  # Section 8: Extra `coordPathMap` overrides not already implied by `h.entries`
  var extraByHandle = initTable[string, seq[tuple[coords: ArgTreeCoords5, path: string]]]()
  for k, v in ds.coordPathMap.mpairs:
    var impliedByEntry = false
    if k.handleId in st.handles and v in st.handles[k.handleId].entries:
      if st.handles[k.handleId].entries[v].argCoords == k.coords:
        impliedByEntry = true
    if not impliedByEntry:
      extraByHandle.mgetOrPut(k.handleId, @[]).add((k.coords, v))
  result.putU32BE(uint32(extraByHandle.len))
  for chid, list in extraByHandle.mpairs:
    result.putString16(chid)
    result.putU32BE(uint32(list.len))
    for item in list:
      for b in item.coords: result.add(b)
      result.putString16(item.path)

  # Section 9 (version >= 3): physical record table, including retained delta bases
  block:
    result.putU32BE(uint32(ds.packObjectLocs.len))
    for oid, meta in ds.packObjectLocs:
      result.putBytes32(oid)
      result.putU32BE(meta.segId)
      result.putU64BE(meta.offset)
      result.putU32BE(uint32(meta.recBytes))
      result.add(meta.rpkKind)
      result.putU32BE(uint32(meta.uncompressedLen))
      result.putBytes32(meta.baseOid)

  # Section 10 (version >= 4): recipe entries as step deltas, every base before the recipes built on it.
  # Lifecycle fields are in section 4, which lists no entries for a recipe.
  block:
    result.putU32BE(uint32(recipeIds.len))
    var written = initHashSet[Digest256]()
    for first in recipeIds:
      var chain: seq[Digest256]
      var inChain = initHashSet[Digest256]()
      var cur = first
      while cur notin written and cur notin inChain:
        chain.add(cur)
        inChain.incl(cur)
        let base = st.gitObjects256[cur].recipeBase
        if base notin st.gitObjects256 or not st.gitObjects256[base].isTreeRecipe or
           st.gitObjects256[base].lifecycle == olcReclaimed:
          break
        cur = base
      for i in countdown(chain.high, 0):
        let oid = chain[i]
        let base = st.gitObjects256[oid].recipeBase
        # A base that is not written yet closes a cycle of hints: write this one in full.
        if base in written:
          result.putTreeRecipe(oid, base, st.gitObjects256[base].treeEntries,
                               st.gitObjects256[oid].treeEntries)
        else:
          result.putTreeRecipe(oid, default(Digest256), [], st.gitObjects256[oid].treeEntries)
        written.incl(oid)

  # Section 11 (version >= 5): topologically ordered pinned mount snapshots + LtHash1024 workspaces
  block:
    proc putWorkspaceEntries(dst: var seq[byte], wsSt: LtWorkspaceState) =
      var lpaths: seq[string]
      for lp in wsSt.leaves.keys: lpaths.add(lp)
      lpaths.sort()
      dst.putU32BE(uint32(lpaths.len))
      for lp in lpaths:
        let lv = wsSt.leaves[lp]
        dst.putString16(lp)
        dst.putString16(lv.mode)
        dst.putBytes32(lv.oid)
      var mprefs: seq[string]
      for mp in wsSt.mounts.keys: mprefs.add(mp)
      mprefs.sort()
      dst.putU32BE(uint32(mprefs.len))
      for mp in mprefs:
        let mv = wsSt.mounts[mp]
        dst.putString16(mp)
        dst.putBytes32(mv.childStepId)
        dst.putString16(mv.childHintId)

    var allSnapIds: seq[Digest256]
    for sid in st.pinnedMountSnapshots.keys:
      allSnapIds.add(sid)
    allSnapIds.sort(proc(a, b: Digest256): int = cmp(digestToHex(a), digestToHex(b)))

    var orderedSnaps: seq[Digest256]
    var emittedSnaps = initHashSet[Digest256]()
    var visitingSnaps = initHashSet[Digest256]()
    proc emitSnapTopo(sid: Digest256) =
      if sid in emittedSnaps:
        return
      doAssert sid notin visitingSnaps, "Cycle in pinnedMountSnapshots during RIS1 v5 encode"
      doAssert sid in st.pinnedMountSnapshots, "Missing child pinnedMountSnapshot during RIS1 v5 encode"
      visitingSnaps.incl(sid)
      let snap = st.pinnedMountSnapshots[sid]
      var childPrefs: seq[string]
      for mp in snap.mounts.keys: childPrefs.add(mp)
      childPrefs.sort()
      for mp in childPrefs:
        emitSnapTopo(snap.mounts[mp].childStepId)
      visitingSnaps.excl(sid)
      emittedSnaps.incl(sid)
      orderedSnaps.add(sid)

    for sid in allSnapIds:
      emitSnapTopo(sid)

    result.putU32BE(uint32(orderedSnaps.len))
    for sid in orderedSnaps:
      let snap = st.pinnedMountSnapshots[sid]
      result.putBytes32(sid)
      result.add(if snap.sha1Namespace: 1'u8 else: 0'u8)
      let serLt = serializeLtHash1024(snap.ltHash)
      for b in serLt: result.add(b)
      putWorkspaceEntries(result, snap)

    var wsIds: seq[string]
    for wid in st.workspaces.keys: wsIds.add(wid)
    wsIds.sort()
    result.putU32BE(uint32(wsIds.len))
    for wid in wsIds:
      let ws = st.workspaces[wid]
      let sid = ws.state.stepId()
      let reusesPinned = ws.state.frozen and (sid in st.pinnedMountSnapshots) and
                         (st.pinnedMountSnapshots[sid] == ws.state)
      var wflags = 0'u8
      if ws.state.sha1Namespace: wflags = wflags or 0x01'u8
      if ws.state.frozen:        wflags = wflags or 0x02'u8
      if reusesPinned:           wflags = wflags or 0x04'u8
      result.putString16(wid)
      result.add(wflags)
      result.putBytes32(sid)
      let serLt = serializeLtHash1024(ws.state.ltHash)
      for b in serLt: result.add(b)
      if not reusesPinned:
        putWorkspaceEntries(result, ws.state)

  # Trailing 16-byte SHA-256 snapshot checksum
  let snapTag = computeTag16(result)
  for b in snapTag:
    result.add(b)

proc pruneSupersededWalSegments(ds: RoCaosDiskStore) =
  ## Only after a durable `index.snap` covering `walSegId`: unlinks every older segment.
  var removed = false
  for segId in ds.walFirstSegId ..< ds.walSegId:
    if unlinkIdempotent(walSegmentPath(ds.dir, segId)):
      removed = true
  ds.walFirstSegId = ds.walSegId
  if removed:
    fsyncDirectory(ds.dir)
    ds.walHistoryPruned = true

proc reclaimDeadCells(ds: RoCaosDiskStore) =
  ## Rewrites `cells.slab` as a sparse file holding only the 4 KiB blocks of live cell spans.
  ## Cell indices do not move, so WAL records, `index.snap` and open readers stay valid (a
  ## reader keeps the old file through its descriptor).
  ##
  ## Only right after `writeIndexSnapshot`, and only once WAL history has been pruned: a
  ## byte-`0` replay needs every cell ever written, the snapshot needs the live ones.
  if not ds.walHistoryPruned or ds.pendingCellsBytes.len > 0:
    return
  const Block = int64(PageBytes)
  let st = ds.store
  var blocks: HashSet[int64]
  proc keep(startIdx: uint64, count: uint16) =
    if count > 0'u16:
      let first = int64(startIdx) * CellBytes div Block
      let last = (int64(startIdx + uint64(count)) * CellBytes - 1) div Block
      for b in first .. last: blocks.incl(b)
  for span in ds.canonicalCellSpans.values:
    keep(span.startIdx, span.count)
  for c, orec in st.objects.mpairs:
    if orec.lifecycle == olcReclaimed:
      orec.hasDiskCellSpan = false ## its cells may be dropped; a new life gets a new span
    elif orec.hasDiskCellSpan:
      keep(orec.diskCellStartIdx, orec.diskCellCount)

  var info: Stat
  if posix.fstat(ds.cellsFd, info) != 0:
    raiseOSError(osLastError(), "posix.fstat failed on cells.slab")
  let dead = int64(info.st_blocks) * 512 - int64(blocks.len) * Block
  if dead < max(CellReclaimMinBytes, int64(blocks.len) * Block):
    return ## amortizes the rewrite over at least as many dead bytes as live ones

  let size = int64(info.st_size)
  inc ds.snapshotWriteSeq
  let tmpPath = ds.dir / (CellsSlabTmpPrefix & $getCurrentProcessId() & "." & $ds.snapshotWriteSeq)
  let fd = posix.open(tmpPath.cstring, O_RDWR or O_CREAT or O_TRUNC, 0o644)
  if fd < 0:
    raiseOSError(osLastError(), "Failed to create " & tmpPath)
  try:
    ftruncateChecked(fd, size)
    var ordered = toSeq(blocks.items)
    ordered.sort()
    for b in ordered:
      let off = b * Block
      let want = int(min(Block, size - off))
      if want <= 0: continue
      let data = preadExactFd(ds.cellsFd, off, want)
      checkDiskInvariant(data.len == want, "Short read while compacting cells.slab")
      var done = 0
      while done < want:
        let rc = posix.pwrite(fd, unsafeAddr data[done], want - done, Off(off + done))
        if rc < 0:
          if errno == EINTR: continue
          raiseOSError(osLastError(), "posix.pwrite failed on " & tmpPath)
        done += rc
    fsyncChecked(fd)
    inc ds.fsyncCountCells
    if c_rename_atomic(tmpPath.cstring, ds.cellsPath.cstring) != 0:
      raiseOSError(osLastError(), "Atomic rename to cells.slab failed")
  except CatchableError:
    discard posix.close(fd)
    discard unlinkIdempotent(tmpPath)
    raise
  discard posix.close(ds.cellsFd)
  ds.cellsFd = fd
  discard seekEndChecked(fd)
  fsyncDirectory(ds.dir)

proc writeIndexSnapshot*(ds: RoCaosDiskStore) =
  ## Persists an atomic `RIS1` startup index snapshot (`index.snap`) after `ds.syncOrdered()`:
  ## writes `index.snap.tmp.<pid>.<seq>` -> `fsync` -> `close` -> `rename` -> `fsyncDirectory`.
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  ds.store.pruneUnreachablePinnedMountSnapshots()
  ds.flushDirtyTouchesToWal()
  ds.syncOrdered()
  if ds.walSegId == 0'u32:
    # Move off the legacy single-file WAL so that this snapshot can supersede it.
    ds.rollWalSegment()
    ds.walEndOffset = ds.walSegBytes

  var lastWalTag16: array[16, byte]
  if ds.walEndOffset >= uint64(RecordTagBytes):
    let tagSeq = preadExactFd(ds.walFd, int64(ds.walEndOffset) - int64(RecordTagBytes), RecordTagBytes)
    doAssert tagSeq.len == RecordTagBytes
    for i in 0 ..< RecordTagBytes:
      lastWalTag16[i] = tagSeq[i]

  let img = ds.encodeIndexSnapshotImage(lastWalTag16)
  inc ds.snapshotWriteSeq
  let pid = getCurrentProcessId()
  let tmpPath = ds.dir / (IndexSnapshotTmpPrefix & $pid & "." & $ds.snapshotWriteSeq)
  let tmpFd = posix.open(tmpPath.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o644)
  if tmpFd < 0:
    raiseOSError(osLastError(), "Failed to create temporary index snapshot " & tmpPath)
  try:
    writeAllFd(tmpFd, img)
    fsyncChecked(tmpFd)
    inc ds.fsyncCountSnap
  finally:
    discard posix.close(tmpFd)

  if c_rename_atomic(tmpPath.cstring, ds.snapPath.cstring) != 0:
    discard unlinkIdempotent(tmpPath)
    raiseOSError(osLastError(), "Atomic rename to index.snap failed")
  fsyncDirectory(ds.dir)
  ds.walFramesSinceSnapshot = 0
  ds.pruneSupersededWalSegments()
  ds.reclaimDeadCells()

type
  WalSegmentPreScan = object
    unlinkedSegs: HashSet[uint32]
    sealedSegBytes: Table[uint32, uint64]
    seg1HasPackBytes: bool
    maxCommittedSegId: uint32
    firstStopOffset: int
    stoppedEarly: bool
    hasCellCommits: bool

  WalChunk = object
    ## The part of one WAL segment that lies in the replay buffer.
    segId: uint32
    fileStart: int64
    bufStart: int
    size: int64 ## Size of the segment file

  WalFiles = object
    fds: Table[uint32, cint]
    sizes: Table[uint32, int64]

  ParsedIndexSnapshot = object
    snapWalSegId: uint32
    snapWalOffset: uint64
    snapCellsCount: uint64
    maxSegmentBytes: int64
    activeSegId: uint32
    segmentsUnlinkedTotal: int
    lastWalTag16: array[16, byte]
    store: RoCaosStore
    segments: Table[uint32, PackSegmentInfo]
    packObjectLocs: Table[Digest256, PackRecordMeta]
    packBlobLocs: Table[Digest256, PackSlabLoc]
    canonicalCellSpans: Table[CanonicalC32, tuple[startIdx: uint64, count: uint16]]
    coordPathMap: Table[tuple[handleId: string, coords: ArgTreeCoords5], string]

func safeSnapTableCap(cnt: uint64): int {.inline.} =
  max(16, int(min(cnt * 2'u64, 16_777_216'u64)))

proc hasValidWalFrameAfter(walSlice: openArray[byte], searchFrom: int): bool =
  ## Scans `walSlice[searchFrom .. ^1]` byte-by-byte for any header- and 128-bit-tag-valid
  ## `RWL1` frame. Distinguishes mid-WAL corruption from an actual torn tail frame.
  if searchFrom >= walSlice.len or walSlice.len - max(0, searchFrom) < WalMinRecordBytes:
    return false
  var off = max(0, searchFrom)
  let limit = walSlice.len - WalMinRecordBytes
  while off <= limit:
    if walSlice[off] != byte(ord('R')) or walSlice[off + 1] != byte(ord('W')) or
       walSlice[off + 2] != byte(ord('L')) or walSlice[off + 3] != byte(ord('1')):
      inc off
      continue
    var hdrPos = off + 4
    var bodyLenU32: uint32
    if (not readU32BE(walSlice, hdrPos, bodyLenU32)) or
       int(bodyLenU32) < WalCommonBodyHeaderBytes or
       int64(bodyLenU32) > MaxSlabPayloadBytes:
      inc off
      continue
    let bodyLen = int(bodyLenU32)
    let recTotal = WalHeaderBytes + bodyLen + RecordTagBytes
    if off + recTotal > walSlice.len:
      inc off
      continue
    var pos = off + WalHeaderBytes
    let opByte = walSlice[pos]; inc pos
    let rkByte = walSlice[pos]; inc pos
    var recGraceU16: uint16
    var reqActiveSegId: uint32
    if opByte > uint8(ord(high(WalOpKind))) or
       rkByte > uint8(ord(high(RingModulusKind))) or
       (not readU16BE(walSlice, pos, recGraceU16)) or recGraceU16 == 0'u16 or
       (not readU32BE(walSlice, pos, reqActiveSegId)) or reqActiveSegId == 0'u32:
      inc off
      continue
    let expectedTag = computeTag16(walSlice.toOpenArray(off, off + WalHeaderBytes + bodyLen - 1))
    var gotTag: array[16, byte]
    var tagPos = off + WalHeaderBytes + bodyLen
    if readBytesFixed[16](walSlice, tagPos, gotTag) and gotTag == expectedTag:
      return true
    inc off
  false

proc preScanWalSegments(walSlice: openArray[byte]): WalSegmentPreScan =
  ## Pre-scans checksum-valid `RWL1` frames for:
  ##   - `unlinkedSegs` (`walUnlinkPackSegment` & `walEvacuatePackSegment`),
  ##   - `sealedSegBytes` (`walRollPackSegment(sealedSegId, sealedBytes, newSegId)`),
  ##   - `seg1HasPackBytes` (whether any checksum-valid frame references pack bytes in seg `1` or rolls past seg `1`),
  ##   - mid-WAL corruption lookahead (refuses with `RoCaosCorruptionError` if a valid `RWL1` frame follows a bad byte).
  result.unlinkedSegs = initHashSet[uint32]()
  result.sealedSegBytes = initTable[uint32, uint64]()
  result.maxCommittedSegId = 1'u32
  var wOff = 0
  while wOff + WalMinRecordBytes <= walSlice.len:
    if walSlice[wOff + 0] != byte(ord('R')) or walSlice[wOff + 1] != byte(ord('W')) or
       walSlice[wOff + 2] != byte(ord('L')) or walSlice[wOff + 3] != byte(ord('1')):
      break
    var hdrPos = wOff + 4
    var bodyLenU32: uint32
    if not readU32BE(walSlice, hdrPos, bodyLenU32): break
    if int(bodyLenU32) < WalCommonBodyHeaderBytes or int64(bodyLenU32) > MaxSlabPayloadBytes:
      break
    let bodyLen = int(bodyLenU32)
    let recTotal = WalHeaderBytes + bodyLen + RecordTagBytes
    if wOff + recTotal > walSlice.len:
      break
    let expectedTag = computeTag16(walSlice.toOpenArray(wOff, wOff + WalHeaderBytes + bodyLen - 1))
    var gotTag: array[16, byte]
    var tagPos = wOff + WalHeaderBytes + bodyLen
    if not readBytesFixed[16](walSlice, tagPos, gotTag) or gotTag != expectedTag:
      break
    if walSlice[wOff + WalHeaderBytes] == uint8(ord(walSegmentHeader)):
      wOff += recTotal ## written around a rollover: its watermarks commit nothing
      continue
    var hdrBodyPos = wOff + WalHeaderBytes + 4
    var reqActiveSegId: uint32
    var reqPackEnd, reqCellsEnd: uint64
    if readU32BE(walSlice, hdrBodyPos, reqActiveSegId) and
       readU64BE(walSlice, hdrBodyPos, reqPackEnd) and
       readU64BE(walSlice, hdrBodyPos, reqCellsEnd):
      if (reqActiveSegId == 1'u32 and reqPackEnd > 0'u64) or reqActiveSegId > 1'u32:
        result.seg1HasPackBytes = true
      if reqActiveSegId > result.maxCommittedSegId:
        result.maxCommittedSegId = reqActiveSegId
      if reqCellsEnd > 0'u64:
        result.hasCellCommits = true
    let opByte = walSlice[wOff + WalHeaderBytes]
    if opByte <= uint8(ord(high(WalOpKind))):
      let op = WalOpKind(opByte)
      var payloadPos = wOff + WalHeaderBytes + WalCommonBodyHeaderBytes
      let bodyEnd = wOff + WalHeaderBytes + bodyLen
      if op == walRollPackSegment and payloadPos + 16 == bodyEnd:
        var sealedSegId, newSegId: uint32
        var sealedBytes: uint64
        if readU32BE(walSlice, payloadPos, sealedSegId) and
           readU64BE(walSlice, payloadPos, sealedBytes) and
           readU32BE(walSlice, payloadPos, newSegId) and
           sealedSegId >= 1'u32 and newSegId == sealedSegId + 1'u32:
          result.sealedSegBytes[sealedSegId] = sealedBytes
          if newSegId > result.maxCommittedSegId:
            result.maxCommittedSegId = newSegId
          if sealedSegId == 1'u32:
            result.seg1HasPackBytes = true
      elif op == walUnlinkPackSegment and payloadPos + 4 == bodyEnd:
        var uSeg: uint32
        if readU32BE(walSlice, payloadPos, uSeg) and uSeg >= 1'u32:
          result.unlinkedSegs.incl(uSeg)
      elif op == walEvacuatePackSegment and payloadPos + 8 <= bodyEnd:
        var oldSeg: uint32
        if readU32BE(walSlice, payloadPos, oldSeg) and oldSeg >= 1'u32:
          result.unlinkedSegs.incl(oldSeg)
    wOff += recTotal
  result.firstStopOffset = wOff
  result.stoppedEarly = (wOff < walSlice.len)
  if result.stoppedEarly and hasValidWalFrameAfter(walSlice, wOff + 1):
    raiseDiskCorruption(
      "Mid-file corruption in handles.wal: valid RWL1 frame follows corrupt byte at offset " & $wOff
    )

proc verifyCommittedSegmentsPresentOnDisk(scan: WalSegmentPreScan,
                                          diskSegSizes: Table[uint32, int64],
                                          checkSeg1: bool = true) =
  for sid, reqBytes in scan.sealedSegBytes:
    if sid notin scan.unlinkedSegs:
      checkNoDiskCorruption(
        sid in diskSegSizes and diskSegSizes[sid] >= int64(reqBytes),
        "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
      )
  if checkSeg1 and (1'u32 notin scan.unlinkedSegs):
    if scan.seg1HasPackBytes or (diskSegSizes.len > 0 and 1'u32 notin diskSegSizes):
      checkNoDiskCorruption(
        1'u32 in diskSegSizes,
        "Missing committed pack segment " & packSegmentFileName(1'u32)
      )

proc validWalFrameLen(buf: openArray[byte], at: int): int =
  ## Length of the tag-valid `RWL1` frame at `at`, or `0`.
  if at + WalMinRecordBytes > buf.len or buf[at] != byte(ord('R')) or
     buf[at + 1] != byte(ord('W')) or buf[at + 2] != byte(ord('L')) or buf[at + 3] != byte(ord('1')):
    return 0
  var pos = at + 4
  var bodyLen: uint32
  if not readU32BE(buf, pos, bodyLen) or int(bodyLen) < WalCommonBodyHeaderBytes or
     int64(bodyLen) > MaxSlabPayloadBytes:
    return 0
  let total = WalHeaderBytes + int(bodyLen) + RecordTagBytes
  if at + total > buf.len:
    return 0
  let tag = computeTag16(buf.toOpenArray(at, at + total - RecordTagBytes - 1))
  for i in 0 ..< RecordTagBytes:
    if buf[at + total - RecordTagBytes + i] != tag[i]:
      return 0
  total

proc readWalChunks(wal: WalFiles, fromSegId: uint32, fromOff: int64,
                   buf: var seq[byte], chunks: var seq[WalChunk]) =
  ## Concatenates the segments from `(fromSegId, fromOff)` on, refusing a gap in the sequence
  ## or a segment whose header does not match the predecessor on disk.
  buf = @[]
  chunks = @[]
  var ids: seq[uint32]
  for id in wal.sizes.keys:
    if id >= fromSegId: ids.add(id)
  ids.sort()
  for k, id in ids:
    if k > 0:
      checkNoDiskCorruption(id == ids[k - 1] + 1'u32,
        "Missing WAL segment " & walSegmentFileName(ids[k - 1] + 1'u32))
    let start = if id == fromSegId: fromOff else: 0'i64
    let size = wal.sizes[id]
    let at = buf.len
    chunks.add(WalChunk(segId: id, fileStart: start, bufStart: at, size: size))
    if size > start:
      buf.add(preadExactFd(wal.fds[id], start, int(size - start)))
    if k == 0:
      continue
    let frameLen = validWalFrameLen(buf, at)
    if frameLen == 0:
      continue ## torn or damaged: replay decides which
    let body = at + WalHeaderBytes + WalCommonBodyHeaderBytes
    let prevId = id - 1'u32
    let prevSize = wal.sizes[prevId]
    var pos = body
    var namedId: uint32
    var namedLen: uint64
    var ok = buf[at + WalHeaderBytes] == uint8(ord(walSegmentHeader)) and
             frameLen == WalMinRecordBytes + 4 + 8 + RecordTagBytes and
             readU32BE(buf, pos, namedId) and readU64BE(buf, pos, namedLen) and
             namedId == prevId and namedLen == uint64(prevSize)
    if ok and prevSize >= int64(RecordTagBytes):
      let tail = preadExactFd(wal.fds[prevId], prevSize - RecordTagBytes, RecordTagBytes)
      ok = tail.len == RecordTagBytes
      for i in 0 ..< tail.len:
        ok = ok and tail[i] == buf[pos + i]
    checkNoDiskCorruption(ok,
      "WAL segment " & walSegmentFileName(id) & " does not continue " & walSegmentFileName(prevId))

proc startsWithSegmentHeader(wal: WalFiles, segId: uint32): bool =
  if wal.sizes.getOrDefault(segId) < int64(WalMinRecordBytes):
    return false
  let head = preadExactFd(wal.fds[segId], 0, WalHeaderBytes + 1)
  head.len == WalHeaderBytes + 1 and head[WalHeaderBytes] == uint8(ord(walSegmentHeader))

proc tryDecodeAndValidateIndexSnapshot(dir: string, wal: WalFiles,
                                       origCellsBytes: int64,
                                       diskSegSizes: Table[uint32, int64],
                                       outSnap: var ParsedIndexSnapshot,
                                       outTailWalBuf: var seq[byte],
                                       outTailChunks: var seq[WalChunk],
                                       outTailScan: var WalSegmentPreScan): bool =
  let snapPath = dir / IndexSnapshotFileName
  let sfd = posix.open(snapPath.cstring, O_RDONLY)
  if sfd < 0:
    return false
  var buf: seq[byte]
  try:
    buf = readEntireFd(sfd)
  finally:
    discard posix.close(sfd)

  if buf.len < 8 + RecordTagBytes:
    return false
  if buf[0] != byte(ord('R')) or buf[1] != byte(ord('I')) or
     buf[2] != byte(ord('S')) or buf[3] != byte(ord('1')):
    return false

  let payloadEnd = buf.len - RecordTagBytes
  let expectedTag = computeTag16(buf.toOpenArray(0, payloadEnd - 1))
  var gotTag: array[16, byte]
  var tagPos = payloadEnd
  if not readBytesFixed[16](buf, tagPos, gotTag) or gotTag != expectedTag:
    return false

  var pos = 4
  var ver: uint32
  if not readU32BE(buf, pos, ver) or
     ver notin [IndexSnapshotVersion, IndexSnapshotVersionSha1, IndexSnapshotVersionFramed,
                IndexSnapshotVersionRecipes, IndexSnapshotVersionWorkspaces,
                IndexSnapshotVersionSegmentedWal, IndexSnapshotVersionHorizon]:
    return false
  if not readU64BE(buf, pos, outSnap.snapWalOffset): return false
  if not readU64BE(buf, pos, outSnap.snapCellsCount): return false
  if not readI64BE(buf, pos, outSnap.maxSegmentBytes): return false
  if outSnap.maxSegmentBytes < MinMaxSegmentBytes: return false
  if not readU32BE(buf, pos, outSnap.activeSegId) or outSnap.activeSegId == 0'u32: return false
  var unlinkedTotI32: int32
  if not readI32BE(buf, pos, unlinkedTotI32) or unlinkedTotI32 < 0: return false
  outSnap.segmentsUnlinkedTotal = int(unlinkedTotI32)
  if not readBytesFixed[16](buf, pos, outSnap.lastWalTag16): return false
  outSnap.snapWalSegId = 0'u32 ## `v1`..`v5` describe the legacy `handles.wal`
  if ver >= IndexSnapshotVersionSegmentedWal and not readU32BE(buf, pos, outSnap.snapWalSegId):
    return false
  var horizonI32 = 0'i32
  if ver >= IndexSnapshotVersionHorizon and
     (not readI32BE(buf, pos, horizonI32) or horizonI32 < 0):
    return false

  # Cross-verify WAL & cells.slab watermarks before deserializing tables!
  if outSnap.snapCellsCount > uint64(origCellsBytes div int64(CellBytes)):
    return false
  let covSeg = outSnap.snapWalSegId
  if covSeg in wal.sizes:
    if outSnap.snapWalOffset > uint64(wal.sizes[covSeg]):
      return false
    if outSnap.snapWalOffset > 0'u64:
      if outSnap.snapWalOffset < uint64(WalMinRecordBytes):
        return false
      let diskTag = preadExactFd(wal.fds[covSeg],
        int64(outSnap.snapWalOffset) - int64(RecordTagBytes), RecordTagBytes)
      if diskTag.len != RecordTagBytes:
        return false
      for i in 0 ..< RecordTagBytes:
        if diskTag[i] != outSnap.lastWalTag16[i]:
          return false
  elif outSnap.snapWalOffset > 0'u64 or ver >= IndexSnapshotVersionSegmentedWal:
    return false

  # Pre-scan post-snapshot WAL tail (`O(tail)`) so any post-snapshot unlinks or newly sealed
  # segments are accounted for before verifying on-disk segment files (`design/caos-store-and-gc.md:83`).
  readWalChunks(wal, covSeg, int64(outSnap.snapWalOffset), outTailWalBuf, outTailChunks)
  outTailScan = preScanWalSegments(outTailWalBuf)
  verifyCommittedSegmentsPresentOnDisk(outTailScan, diskSegSizes, checkSeg1 = false)

  if pos >= payloadEnd: return false
  let rkByte = buf[pos]; inc pos
  if rkByte > uint8(ord(high(RingModulusKind))): return false
  var graceI32, epochI32: int32
  if not readI32BE(buf, pos, graceI32) or graceI32 < 1: return false
  if not readI32BE(buf, pos, epochI32) or epochI32 < 0: return false

  var st = newRoCaosStore(graceEpochs = int(graceI32), ringKind = RingModulusKind(rkByte))
  st.currentEpoch = int(epochI32)
  st.commitHorizonDepth = int(horizonI32)
  st.historyShallow = ver >= IndexSnapshotVersionHorizon

  var statVals: array[18, int64]
  for i in 0 ..< 18:
    if not readI64BE(buf, pos, statVals[i]): return false
  st.stats.packetsIngested              = int(statVals[0])
  st.stats.wirePayloadBytesIngested     = int(statVals[1])
  st.stats.cellsAppendedToSlabs         = int(statVals[2])
  st.stats.pagesAllocated               = int(statVals[3])
  st.stats.packSlabEntriesAppended      = int(statVals[4])
  st.stats.packSlabBytesAppended        = int(statVals[5])
  st.stats.packSlabLiveBytes            = int(statVals[6])
  st.stats.singlePacketGitDeltasApplied = int(statVals[7])
  st.stats.packSlabGitDeltasApplied     = int(statVals[8])
  st.stats.uniqueCanonicalObjects       = int(statVals[9])
  st.stats.canonicalDedupHits           = int(statVals[10])
  st.stats.reducerHijacksRejected       = int(statVals[11])
  st.stats.corruptedCellsIsolated       = int(statVals[12])
  st.stats.sealsEmitted                 = int(statVals[13])
  st.stats.conflictsEmitted             = int(statVals[14])
  st.stats.tombstonedObjects            = int(statVals[15])
  st.stats.revivedObjects               = int(statVals[16])
  st.stats.reclaimedObjects             = int(statVals[17])

  # Section 1: Segment Table + physical segment size verification
  var segCount: uint32
  if not readU32BE(buf, pos, segCount) or segCount == 0'u32: return false
  if not hasRemainingRecords(uint64(segCount), 25, pos, payloadEnd): return false
  outSnap.segments = initTable[uint32, PackSegmentInfo](safeSnapTableCap(uint64(segCount)))
  for _ in 0'u32 ..< segCount:
    var sid: uint32
    var commBytes: uint64
    var recCntI32: int32
    var recBytesI64: int64
    if not readU32BE(buf, pos, sid) or sid == 0'u32 or sid > outSnap.activeSegId:
      return false
    if not readU64BE(buf, pos, commBytes): return false
    if pos >= payloadEnd: return false
    let sflags = buf[pos]; inc pos
    if not readI32BE(buf, pos, recCntI32) or recCntI32 < 0: return false
    if not readI64BE(buf, pos, recBytesI64) or recBytesI64 < 0: return false
    let isSealed = (sflags and 0x01'u8) != 0'u8
    let isUnlinked = (sflags and 0x02'u8) != 0'u8
    if (not isUnlinked) and (sid notin outTailScan.unlinkedSegs):
      if isSealed:
        checkNoDiskCorruption(
          sid in diskSegSizes and uint64(diskSegSizes[sid]) >= commBytes,
          "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
        )
        if uint64(diskSegSizes[sid]) != commBytes:
          return false
      else:
        if sid in outTailScan.sealedSegBytes:
          let reqSealed = outTailScan.sealedSegBytes[sid]
          checkNoDiskCorruption(
            sid in diskSegSizes and uint64(diskSegSizes[sid]) >= reqSealed,
            "Missing or truncated committed sealed pack segment " & packSegmentFileName(sid)
          )
        else:
          checkNoDiskCorruption(
            sid in diskSegSizes,
            "Missing active pack segment " & packSegmentFileName(sid)
          )
          if uint64(diskSegSizes[sid]) < commBytes:
            return false
    outSnap.segments[sid] = PackSegmentInfo(
      segId: sid,
      fd: -1,
      committedBytes: commBytes,
      queuedEndOffset: commBytes,
      sealed: isSealed,
      unlinked: isUnlinked,
      nonReclaimedRecordCount: int(recCntI32),
      nonReclaimedRecordBytes: recBytesI64
    )
  if outSnap.activeSegId notin outSnap.segments:
    return false
  let actSeg = outSnap.segments[outSnap.activeSegId]
  if actSeg.unlinked or actSeg.sealed:
    return false

  # Section 2: Canonical Cell Objects (`0 ..< objCount`)
  var objCount: uint32
  if not readU32BE(buf, pos, objCount): return false
  if not hasRemainingRecords(uint64(objCount), 78, pos, payloadEnd): return false
  var objKeys = newSeq[CanonicalC32](int(objCount))
  st.objects = initTable[CanonicalC32, CanonicalObjectRecord](safeSnapTableCap(uint64(objCount)))
  outSnap.canonicalCellSpans = initTable[CanonicalC32, tuple[startIdx: uint64, count: uint16]](safeSnapTableCap(uint64(objCount)))
  for idx in 0 ..< int(objCount):
    var c: CanonicalC32
    var invDig: Digest256
    var refI32, crI32, tombI32: int32
    if not readBytesFixed[32](buf, pos, c): return false
    objKeys[idx] = c
    if pos >= payloadEnd: return false
    let lcByte = buf[pos]; inc pos
    if lcByte > uint8(ord(high(ObjectLifecycle))): return false
    if not readI32BE(buf, pos, refI32): return false
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readBytesFixed[32](buf, pos, invDig): return false
    if pos >= payloadEnd: return false
    let hasSpan = buf[pos] != 0'u8; inc pos
    var orec = CanonicalObjectRecord(
      c: c,
      lifecycle: ObjectLifecycle(lcByte),
      refCount: int(refI32),
      createdEpoch: int(crI32),
      tombstonedEpoch: int(tombI32),
      invariantDigest: invDig
    )
    if hasSpan:
      var sStart: uint64
      var sCount: uint16
      if not readU64BE(buf, pos, sStart): return false
      if not readU16BE(buf, pos, sCount) or sCount == 0'u16: return false
      if sStart + uint64(sCount) > outSnap.snapCellsCount: return false
      if pos >= payloadEnd: return false
      let hasInv32 = buf[pos] != 0'u8; inc pos
      if hasInv32:
        var inv32: array[32, byte]
        if not readBytesFixed[32](buf, pos, inv32): return false
        orec.invariantBytes = @(inv32)
      orec.hasDiskCellSpan = true
      orec.diskCellStartIdx = sStart
      orec.diskCellCount = sCount
      orec.cellsLoaded = false
      if orec.lifecycle != olcReclaimed:
        outSnap.canonicalCellSpans[c] = (sStart, sCount)
    else:
      var rawCnt: uint16
      if not readU16BE(buf, pos, rawCnt): return false
      if not hasRemainingRecords(uint64(rawCnt), CellBytes, pos, payloadEnd): return false
      orec.rawCells = newSeq[RoCaosCell](int(rawCnt))
      for k in 0 ..< int(rawCnt):
        if not readCell64(buf, pos, orec.rawCells[k]): return false
      var invLen: uint32
      if not readU32BE(buf, pos, invLen) or int64(invLen) > MaxSlabPayloadBytes: return false
      if not hasRemainingRecords(uint64(invLen), 1, pos, payloadEnd): return false
      orec.invariantBytes = newSeq[byte](int(invLen))
      for k in 0 ..< int(invLen):
        orec.invariantBytes[k] = buf[pos + k]
      pos += int(invLen)
      orec.cellsLoaded = (rawCnt > 0'u16)
    st.objects[c] = ensureMove(orec)

  # Section 3: Pack Blobs (`0 ..< pbCount`) + `packObjectLocs` reconstruction
  var pbCount: uint32
  if not readU32BE(buf, pos, pbCount): return false
  if not hasRemainingRecords(uint64(pbCount), 66, pos, payloadEnd): return false
  var pbKeys = newSeq[Digest256](int(pbCount))
  st.packBlobs = initTable[Digest256, PackBlobRecord](safeSnapTableCap(uint64(pbCount)))
  outSnap.packObjectLocs = initTable[Digest256, PackRecordMeta](64)
  outSnap.packBlobLocs = initTable[Digest256, PackSlabLoc](64)
  for idx in 0 ..< int(pbCount):
    var oid: Digest256
    if not readBytesFixed[32](buf, pos, oid): return false
    pbKeys[idx] = oid
    if pos + 2 > payloadEnd: return false
    let lcByte = buf[pos]; inc pos
    let pkByte = buf[pos]; inc pos
    if lcByte > uint8(ord(high(ObjectLifecycle))) or pkByte > uint8(ord(high(PackStorageKind))):
      return false
    var refI32, crI32, tombI32, touchI32, depthI32, uncompI32, entryBytesI32: int32
    if not readI32BE(buf, pos, refI32): return false
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readI32BE(buf, pos, touchI32): return false
    if not readI32BE(buf, pos, depthI32): return false
    if not readI32BE(buf, pos, uncompI32): return false
    if pos >= payloadEnd: return false
    let inCellSlabs = buf[pos] != 0'u8; inc pos
    var carrierCnt: uint16
    if not readU16BE(buf, pos, carrierCnt): return false
    if not hasRemainingRecords(uint64(carrierCnt), 4, pos, payloadEnd): return false
    var carriers = newSeq[CanonicalC32](int(carrierCnt))
    for k in 0 ..< int(carrierCnt):
      var cIdx: uint32
      if not readU32BE(buf, pos, cIdx) or cIdx >= objCount: return false
      carriers[k] = objKeys[int(cIdx)]
    if not readI32BE(buf, pos, entryBytesI32): return false

    let pk = PackStorageKind(pkByte)
    var baseOid: Digest256
    var hasPinCell = false
    var pinCellC: CanonicalC32
    if pk == pskGitDelta:
      if not readBytesFixed[32](buf, pos, baseOid): return false
      if pos >= payloadEnd: return false
      hasPinCell = buf[pos] != 0'u8; inc pos
      if hasPinCell:
        var pinIdx: uint32
        if not readU32BE(buf, pos, pinIdx) or pinIdx >= objCount: return false
        pinCellC = objKeys[int(pinIdx)]

    if pos >= payloadEnd: return false
    let hasLoc = buf[pos] != 0'u8; inc pos
    var locSeg = 0'u32
    var locOff = 0'u64
    var locRecBytesI32 = 0'i32
    if hasLoc:
      if not readU32BE(buf, pos, locSeg): return false
      if not readU64BE(buf, pos, locOff): return false
      if not readI32BE(buf, pos, locRecBytesI32) or locRecBytesI32 < PackMinRecordBytes: return false
      if locSeg notin outSnap.segments or outSnap.segments[locSeg].unlinked:
        return false
      if locOff + uint64(locRecBytesI32) > outSnap.segments[locSeg].committedBytes:
        return false
      if ObjectLifecycle(lcByte) != olcReclaimed:
        let rkind =
          if pk == pskGitDelta: PackKindRefDelta
          else: rpkKindFor(gokBlob, isSha1Key(oid))
        outSnap.packObjectLocs[oid] = PackRecordMeta(
          segId: locSeg,
          offset: locOff,
          recBytes: int(locRecBytesI32),
          rpkKind: rkind,
          uncompressedLen: int(uncompI32),
          baseOid: baseOid
        )
        outSnap.packBlobLocs[oid] = (locSeg, locOff)

    var brec =
      case pk
      of pskFullBaseBlob:
        PackBlobRecord(
          gitBlobOid: oid,
          lifecycle: ObjectLifecycle(lcByte),
          refCount: int(refI32),
          createdEpoch: int(crI32),
          tombstonedEpoch: int(tombI32),
          lastTouchedEpoch: int(touchI32),
          chainDepth: int(depthI32),
          uncompressedLen: int(uncompI32),
          storedInCellSlabs: inCellSlabs,
          carrierCells: carriers,
          packSlabEntryBytes: int(entryBytesI32),
          hasDiskLoc: hasLoc,
          diskSegId: locSeg,
          diskRecOffset: locOff,
          payloadLoaded: false,
          kind: pskFullBaseBlob
        )
      of pskGitDelta:
        PackBlobRecord(
          gitBlobOid: oid,
          lifecycle: ObjectLifecycle(lcByte),
          refCount: int(refI32),
          createdEpoch: int(crI32),
          tombstonedEpoch: int(tombI32),
          lastTouchedEpoch: int(touchI32),
          chainDepth: int(depthI32),
          uncompressedLen: int(uncompI32),
          storedInCellSlabs: inCellSlabs,
          carrierCells: carriers,
          packSlabEntryBytes: int(entryBytesI32),
          hasDiskLoc: hasLoc,
          diskSegId: locSeg,
          diskRecOffset: locOff,
          payloadLoaded: false,
          kind: pskGitDelta,
          baseBlobOid: baseOid,
          hasPinnedBaseCell: hasPinCell,
          pinnedBaseCellC: pinCellC
        )
    st.packBlobs[oid] = ensureMove(brec)

  # Section 4: Unified `256-Bit` Git Object Index (seed from `packBlobs.mpairs`, then load `tree`/`commit`s)
  var goCount: uint32
  if not readU32BE(buf, pos, goCount): return false
  if not hasRemainingRecords(uint64(goCount), 51, pos, payloadEnd): return false
  st.gitObjects256 = initTable[Digest256, GitObject256Record](safeSnapTableCap(uint64(pbCount) + uint64(goCount)))
  for oid, brec in st.packBlobs.mpairs:
    st.gitObjects256[oid] = GitObject256Record(
      oid256: oid,
      kind: gokBlob,
      lifecycle: brec.lifecycle,
      createdEpoch: brec.createdEpoch,
      tombstonedEpoch: brec.tombstonedEpoch,
      lastTouchedEpoch: brec.lastTouchedEpoch,
      uncompressedLen: brec.uncompressedLen,
      backedByPackBlobs: true,
      hasDiskLoc: brec.hasDiskLoc,
      diskSegId: brec.diskSegId,
      diskRecOffset: brec.diskRecOffset,
      contentLoaded: false
    )
  for _ in 0'u32 ..< goCount:
    var oid: Digest256
    if not readBytesFixed[32](buf, pos, oid): return false
    if pos + 2 > payloadEnd: return false
    let gkByte = buf[pos]; inc pos
    let lcByte = buf[pos]; inc pos
    if gkByte > uint8(ord(high(GitObjectKind))) or lcByte > uint8(ord(high(ObjectLifecycle))):
      return false
    var crI32, tombI32, touchI32, uncompI32: int32
    if not readI32BE(buf, pos, crI32): return false
    if not readI32BE(buf, pos, tombI32): return false
    if not readI32BE(buf, pos, touchI32): return false
    if not readI32BE(buf, pos, uncompI32): return false
    if pos >= payloadEnd: return false
    let hasLoc = buf[pos] != 0'u8; inc pos
    var locSeg = 0'u32
    var locOff = 0'u64
    var locRecBytesI32 = 0'i32
    let gk = GitObjectKind(gkByte)
    let lc = ObjectLifecycle(lcByte)
    if hasLoc:
      if not readU32BE(buf, pos, locSeg): return false
      if not readU64BE(buf, pos, locOff): return false
      if not readI32BE(buf, pos, locRecBytesI32) or locRecBytesI32 < PackMinRecordBytes: return false
      if locSeg notin outSnap.segments or outSnap.segments[locSeg].unlinked:
        return false
      if locOff + uint64(locRecBytesI32) > outSnap.segments[locSeg].committedBytes:
        return false
      if lc != olcReclaimed:
        let rkind = rpkKindFor(gk, isSha1Key(oid))
        outSnap.packObjectLocs[oid] = PackRecordMeta(
          segId: locSeg,
          offset: locOff,
          recBytes: int(locRecBytesI32),
          rpkKind: rkind,
          uncompressedLen: int(uncompI32)
        )
        outSnap.packBlobLocs[oid] = (locSeg, locOff)

    var treeEnts: seq[GitTreeEntry]
    var cTree: Digest256
    var cParents: seq[Digest256]
    if lc != olcReclaimed:
      case gk
      of gokBlob:
        discard
      of gokTree:
        var teCnt: uint32
        if not readU32BE(buf, pos, teCnt): return false
        if not hasRemainingRecords(uint64(teCnt), 36, pos, payloadEnd): return false
        treeEnts = newSeq[GitTreeEntry](int(teCnt))
        for k in 0 ..< int(teCnt):
          if not readString16(buf, pos, treeEnts[k].mode): return false
          if not readString16(buf, pos, treeEnts[k].name): return false
          if not readBytesFixed[32](buf, pos, treeEnts[k].childOid): return false
      of gokCommit:
        var pCnt: uint16
        if not readBytesFixed[32](buf, pos, cTree): return false
        if not readU16BE(buf, pos, pCnt): return false
        if not hasRemainingRecords(uint64(pCnt), 32, pos, payloadEnd): return false
        cParents = newSeq[Digest256](int(pCnt))
        for k in 0 ..< int(pCnt):
          if not readBytesFixed[32](buf, pos, cParents[k]): return false

    st.gitObjects256[oid] = GitObject256Record(
      oid256: oid,
      kind: gk,
      lifecycle: lc,
      createdEpoch: int(crI32),
      tombstonedEpoch: int(tombI32),
      lastTouchedEpoch: int(touchI32),
      uncompressedLen: int(uncompI32),
      backedByPackBlobs: false,
      hasDiskLoc: hasLoc,
      diskSegId: locSeg,
      diskRecOffset: locOff,
      contentLoaded: false,
      treeEntries: treeEnts,
      commitTreeOid: cTree,
      commitParents: cParents
    )

  # Section 6: `gitRefs256`
  var refCount: uint32
  if not readU32BE(buf, pos, refCount): return false
  if not hasRemainingRecords(uint64(refCount), 34, pos, payloadEnd): return false
  st.gitRefs256 = initTable[string, Digest256](safeSnapTableCap(uint64(refCount)))
  for _ in 0'u32 ..< refCount:
    var rname: string
    var roid: Digest256
    if not readString16(buf, pos, rname): return false
    if not readBytesFixed[32](buf, pos, roid): return false
    st.gitRefs256[rname] = roid

  # Section 7: `handles` (also reconstructs entry-bound `coordPathMap` without duplicate strings!)
  var hCount: uint32
  if not readU32BE(buf, pos, hCount): return false
  if not hasRemainingRecords(uint64(hCount), 4200, pos, payloadEnd): return false
  st.handles = initTable[string, RoCaosHandle](safeSnapTableCap(uint64(hCount)))
  outSnap.coordPathMap = initTable[tuple[handleId: string, coords: ArgTreeCoords5], string](safeSnapTableCap(uint64(pbCount)))
  for _ in 0'u32 ..< hCount:
    var hid: string
    if not readString16(buf, pos, hid): return false
    if pos >= payloadEnd: return false
    let redByte = buf[pos]; inc pos
    if redByte > uint8(ord(high(MergeReducerKind))): return false
    var acl: uint32
    if not readU32BE(buf, pos, acl): return false
    if pos >= payloadEnd: return false
    let hrkByte = buf[pos]; inc pos
    if hrkByte > uint8(ord(high(RingModulusKind))): return false
    let h = st.registerHandle(hid, MergeReducerKind(redByte), acl)
    h.ringKind = RingModulusKind(hrkByte)
    h.liquidRing = initLiquidRing16(h.ringKind)
    h.solidRing = initSolidSisRing1024(h.ringKind)
    for i in 0 ..< LiquidLanes:
      if not readU32BE(buf, pos, h.liquidRing.lanes[i]): return false
    for i in 0 ..< SolidLanes:
      if not readU32BE(buf, pos, h.solidRing.lanes[i]): return false
    if not readU64BE(buf, pos, h.logSl2.a): return false
    if not readU64BE(buf, pos, h.logSl2.b): return false
    if not readU64BE(buf, pos, h.logSl2.c): return false
    if not readU64BE(buf, pos, h.logSl2.d): return false
    if not readU64BE(buf, pos, h.nextLogSeq): return false
    if pos >= payloadEnd: return false
    h.hasHeadCommit = buf[pos] != 0'u8; inc pos
    if not readBytesFixed[32](buf, pos, h.headCommitC): return false
    var liqOpsI32, solDiffI32: int32
    if not readI32BE(buf, pos, liqOpsI32): return false
    if not readI32BE(buf, pos, solDiffI32): return false
    h.liquidOpsSinceSeal = int(liqOpsI32)
    h.solidDiffsExpandedTotal = int(solDiffI32)

    var entCnt: uint32
    if not readU32BE(buf, pos, entCnt): return false
    if not hasRemainingRecords(uint64(entCnt), 84, pos, payloadEnd): return false
    h.entries = initTable[string, HandleEntry](safeSnapTableCap(uint64(entCnt)))
    if h.pinnedReducer == mrArgTreeCurry:
      h.flatArgCells = newSeqOfCap[RoCaosCell](int(entCnt))
    for _ in 0'u32 ..< entCnt:
      var epath: string
      var ecoords: ArgTreeCoords5
      var ecell: RoCaosCell
      var ecanIdx: uint32
      var eblob: Digest256
      var epdig: Digest256
      var ehlc: uint64
      if not readString16(buf, pos, epath): return false
      if not readBytesFixed[5](buf, pos, ecoords): return false
      if not readCell64(buf, pos, ecell): return false
      if not readU32BE(buf, pos, ecanIdx) or ecanIdx >= objCount: return false
      let ecan = objKeys[int(ecanIdx)]
      if pos >= payloadEnd: return false
      let eflags = buf[pos]; inc pos
      let ehasBlob = (eflags and 0x01'u8) != 0'u8
      let sameDigest = (eflags and 0x02'u8) != 0'u8
      if ehasBlob:
        var ebIdx: uint32
        if not readU32BE(buf, pos, ebIdx) or ebIdx >= pbCount: return false
        eblob = pbKeys[int(ebIdx)]
      if sameDigest:
        epdig = st.objects[ecan].invariantDigest
      else:
        if not readBytesFixed[32](buf, pos, epdig): return false
      if not readU64BE(buf, pos, ehlc): return false
      h.entries[epath] = HandleEntry(
        path: epath,
        argCoords: ecoords,
        cell: ecell,
        canonical: ecan,
        hasGitBlob: ehasBlob,
        gitBlobOid: eblob,
        payloadDigest: epdig,
        hlcTick: ehlc
      )
      if h.pinnedReducer == mrArgTreeCurry:
        h.flatArgCells.add(ecell)
      outSnap.coordPathMap[(hid, ecoords)] = epath

    var pdCnt: uint32
    if not readU32BE(buf, pos, pdCnt): return false
    if not hasRemainingRecords(uint64(pdCnt), 67, pos, payloadEnd): return false
    for _ in 0'u32 ..< pdCnt:
      var pkey: string
      var dLast, dNow: Digest256
      if not readString16(buf, pos, pkey): return false
      if pos >= payloadEnd: return false
      let dflags = buf[pos]; inc pos
      if not readBytesFixed[32](buf, pos, dLast): return false
      if not readBytesFixed[32](buf, pos, dNow): return false
      h.pendingDiffs[pkey] = PendingKeyDiff(
        hadAtLastSeal: (dflags and 0x01'u8) != 0'u8,
        digestAtLastSeal: dLast,
        hasNow: (dflags and 0x02'u8) != 0'u8,
        digestNow: dNow
      )

    var scCnt: uint32
    if not readU32BE(buf, pos, scCnt): return false
    if not hasRemainingRecords(uint64(scCnt), CellBytes, pos, payloadEnd): return false
    h.sealCells = newSeq[RoCaosCell](int(scCnt))
    for k in 0 ..< int(scCnt):
      if not readCell64(buf, pos, h.sealCells[k]): return false
    var ccCnt: uint32
    if not readU32BE(buf, pos, ccCnt): return false
    if not hasRemainingRecords(uint64(ccCnt), CellBytes, pos, payloadEnd): return false
    h.conflictCells = newSeq[RoCaosCell](int(ccCnt))
    for k in 0 ..< int(ccCnt):
      if not readCell64(buf, pos, h.conflictCells[k]): return false

  # Section 8: Extra `coordPathMap` overrides grouped by `handleId`
  var cpHandleCnt: uint32
  if not readU32BE(buf, pos, cpHandleCnt): return false
  if not hasRemainingRecords(uint64(cpHandleCnt), 6, pos, payloadEnd): return false
  for _ in 0'u32 ..< cpHandleCnt:
    var chid: string
    var itemCnt: uint32
    if not readString16(buf, pos, chid): return false
    if not readU32BE(buf, pos, itemCnt): return false
    if not hasRemainingRecords(uint64(itemCnt), 7, pos, payloadEnd): return false
    for _ in 0'u32 ..< itemCnt:
      var ccoords: ArgTreeCoords5
      var cpath: string
      if not readBytesFixed[5](buf, pos, ccoords): return false
      if not readString16(buf, pos, cpath): return false
      outSnap.coordPathMap[(chid, ccoords)] = ensureMove(cpath)

  if ver >= IndexSnapshotVersionFramed:
    var locCnt: uint32
    if not readU32BE(buf, pos, locCnt): return false
    if not hasRemainingRecords(uint64(locCnt), 85, pos, payloadEnd): return false
    outSnap.packObjectLocs.clear()
    outSnap.packBlobLocs.clear()
    for _ in 0'u32 ..< locCnt:
      var oid: Digest256
      var meta: PackRecordMeta
      var recBytesU32, uncompU32: uint32
      if not readBytesFixed[32](buf, pos, oid): return false
      if not readU32BE(buf, pos, meta.segId): return false
      if not readU64BE(buf, pos, meta.offset): return false
      if not readU32BE(buf, pos, recBytesU32): return false
      if pos >= payloadEnd: return false
      meta.rpkKind = buf[pos]; inc pos
      if not readU32BE(buf, pos, uncompU32): return false
      if not readBytesFixed[32](buf, pos, meta.baseOid): return false
      meta.recBytes = int(recBytesU32)
      meta.uncompressedLen = int(uncompU32)
      if meta.rpkKind notin PackKinds or meta.recBytes < PackMinRecordBytes or
         meta.segId notin outSnap.segments or outSnap.segments[meta.segId].unlinked or
         meta.offset + uint64(meta.recBytes) > outSnap.segments[meta.segId].committedBytes:
        return false
      outSnap.packObjectLocs[oid] = meta
      outSnap.packBlobLocs[oid] = (meta.segId, meta.offset)

  if ver >= IndexSnapshotVersionRecipes:
    var recipeCount: uint32
    if not readU32BE(buf, pos, recipeCount) or
       not hasRemainingRecords(uint64(recipeCount), 72, pos, payloadEnd): return false
    for _ in 0'u32 ..< recipeCount:
      var oid, baseOid: Digest256
      var entries: seq[GitTreeEntry]
      if not readTreeRecipe(buf, pos, payloadEnd, st.gitObjects256, oid, baseOid, entries) or
         oid notin st.gitObjects256: return false
      var grec = st.gitObjects256[oid]
      if grec.kind != gokTree or grec.hasDiskLoc or grec.lifecycle == olcReclaimed or
         grec.isTreeRecipe or grec.treeEntries.len > 0 or oid in outSnap.packObjectLocs or
         serializeTreeRecipe(entries, isSha1Key(oid)).len != grec.uncompressedLen:
        return false
      grec.isTreeRecipe = true
      grec.treeEntries = entries
      grec.recipeBase = baseOid
      st.gitObjects256[oid] = grec

  if ver >= IndexSnapshotVersionWorkspaces:
    proc decodeSnapWorkspaceEntries(src: openArray[byte], p: var int, pEnd: int,
                                    sha1Ns: bool, outState: var LtWorkspaceState): bool =
      var wsSt = newLtWorkspaceState(sha1Ns)
      var leafCnt: uint32
      if not readU32BE(src, p, leafCnt) or
         not hasRemainingRecords(uint64(leafCnt), 43, p, pEnd):
        return false
      for _ in 0'u32 ..< leafCnt:
        var lpath, lmode: string
        var loid: Digest256
        if not readString16(src, p, lpath) or p > pEnd: return false
        if not readString16(src, p, lmode) or p > pEnd: return false
        if not readBytesFixed[32](src, p, loid) or p > pEnd: return false
        if not isValidCanonicalGitPath(lpath) or not isValidLeafMode(lmode) or
           isSha1Key(loid) != sha1Ns or lpath in wsSt.leaves or
           not canPlaceLeafAt(wsSt, lpath):
          return false
        if lmode == "160000":
          if loid in st.gitObjects256 and st.gitObjects256[loid].lifecycle != olcReclaimed:
            if st.gitObjects256[loid].kind != gokCommit:
              return false
        else:
          if loid notin st.gitObjects256 or st.gitObjects256[loid].lifecycle != olcLive or
             st.gitObjects256[loid].kind != gokBlob:
            return false
        wsSt.leaves[lpath] = (mode: lmode, oid: loid)
        wsSt.addAncestorDirCounts(lpath)
        ltHashAddInPlace(wsSt.ltHash, ltHashForLeaf(sha1Ns, lmode, lpath, loid))

      var mntCnt: uint32
      if not readU32BE(src, p, mntCnt) or
         not hasRemainingRecords(uint64(mntCnt), 37, p, pEnd):
        return false
      for _ in 0'u32 ..< mntCnt:
        var mpref, chint: string
        var csid: Digest256
        if not readString16(src, p, mpref) or p > pEnd: return false
        if not readBytesFixed[32](src, p, csid) or p > pEnd: return false
        if not readString16(src, p, chint) or p > pEnd: return false
        if not isValidCanonicalGitPath(mpref) or
           (chint.len > 0 and not isValidWorkspaceId(chint)) or
           not canPlaceMountAt(wsSt, mpref, allowReplaceSameMount = false) or
           csid notin st.pinnedMountSnapshots or
           st.pinnedMountSnapshots[csid].sha1Namespace != sha1Ns:
          return false
        wsSt.mounts[mpref] = (childStepId: csid, childHintId: chint)
        wsSt.addAncestorDirCounts(mpref)
        ltHashAddInPlace(wsSt.ltHash, ltHashForMount(sha1Ns, mpref, csid))

      outState = wsSt
      true

    template snapSlice: untyped = buf.toOpenArray(0, payloadEnd - 1)
    var snapCount: uint32
    if not readU32BE(snapSlice, pos, snapCount) or
       not hasRemainingRecords(uint64(snapCount), 2217, pos, payloadEnd):
      return false
    for _ in 0'u32 ..< snapCount:
      var sid: Digest256
      if not readBytesFixed[32](snapSlice, pos, sid) or pos >= payloadEnd: return false
      let sha1Byte = snapSlice[pos]; inc pos
      if sha1Byte > 1'u8 or sid in st.pinnedMountSnapshots: return false
      var ltBytes: array[LtHashSerializedBytes, byte]
      var storedLt: LtHash1024
      if not readBytesFixed[LtHashSerializedBytes](snapSlice, pos, ltBytes): return false
      if not deserializeLtHash1024(ltBytes, storedLt) or ltHashStepId(storedLt) != sid:
        return false
      var snapState: LtWorkspaceState
      if not decodeSnapWorkspaceEntries(snapSlice, pos, payloadEnd, sha1Byte == 1'u8, snapState):
        return false
      if snapState.ltHash != storedLt:
        return false
      snapState.frozen = true
      snapState.cachedStepId = sid
      snapState.stepIdValid = true
      var mDepth = 0
      var dErr: string
      if not st.checkSnapshotMountClosureAndDepth(snapState, mDepth, dErr):
        return false
      st.pinnedMountSnapshots[sid] = snapState

    var wsCount: uint32
    if not readU32BE(snapSlice, pos, wsCount) or
       (wsCount == 0'u32 and ver == IndexSnapshotVersionWorkspaces) or
       not hasRemainingRecords(uint64(wsCount), 2212, pos, payloadEnd):
      return false
    for _ in 0'u32 ..< wsCount:
      var wid: string
      if not readString16(snapSlice, pos, wid) or pos >= payloadEnd: return false
      if not isValidWorkspaceId(wid) or wid in st.workspaces: return false
      let wflags = snapSlice[pos]; inc pos
      if (wflags and 0xF8'u8) != 0'u8: return false
      let sha1Ns = (wflags and 0x01'u8) != 0'u8
      let isFrozen = (wflags and 0x02'u8) != 0'u8
      let reusesPinned = (wflags and 0x04'u8) != 0'u8
      var sid: Digest256
      var ltBytes: array[LtHashSerializedBytes, byte]
      var storedLt: LtHash1024
      if not readBytesFixed[32](snapSlice, pos, sid): return false
      if not readBytesFixed[LtHashSerializedBytes](snapSlice, pos, ltBytes): return false
      if not deserializeLtHash1024(ltBytes, storedLt) or ltHashStepId(storedLt) != sid:
        return false
      if reusesPinned:
        if (not isFrozen) or sid notin st.pinnedMountSnapshots or
           st.pinnedMountSnapshots[sid].sha1Namespace != sha1Ns or
           st.pinnedMountSnapshots[sid].ltHash != storedLt:
          return false
        st.workspaces[wid] = LtWorkspace(workspaceId: wid, state: st.pinnedMountSnapshots[sid])
      else:
        var wsState: LtWorkspaceState
        if not decodeSnapWorkspaceEntries(snapSlice, pos, payloadEnd, sha1Ns, wsState):
          return false
        if wsState.ltHash != storedLt:
          return false
        wsState.frozen = isFrozen
        wsState.cachedStepId = sid
        wsState.stepIdValid = true
        var mDepth = 0
        var dErr: string
        if not st.checkSnapshotMountClosureAndDepth(wsState, mDepth, dErr):
          return false
        if isFrozen and sid notin st.pinnedMountSnapshots:
          st.pinnedMountSnapshots[sid] = wsState
        st.workspaces[wid] = LtWorkspace(workspaceId: wid, state: wsState)

  for oid in outSnap.packObjectLocs.keys:
    if (oid in st.gitObjects256 and st.gitObjects256[oid].lifecycle == olcReclaimed) or
       (oid in st.packBlobs and st.packBlobs[oid].lifecycle == olcReclaimed) or
       (oid notin st.gitObjects256 and oid notin st.packBlobs):
      st.ghostBases.incl(oid)

  if pos != payloadEnd:
    return false
  outSnap.store = st
  true

# ---------------------------------------------------------------------------
# 7. Cold Disk Open, `index.snap` `O(tail)` Fast Path & Power-Cut Recovery
# ---------------------------------------------------------------------------

proc defaultPathForCoords*(coords: ArgTreeCoords5): string =
  "udp/L" & $coords[0] & "/L" & $coords[1] & "/L" & $coords[2] &
    "/L" & $coords[3] & "/leaf_" & $coords[4] & ".dat"

proc scanPackSegmentRange(segId: uint32, fd: cint, startOff: uint64,
                          packByLoc: var Table[PackSlabLoc, DiskPackRecord],
                          rawRecordsByOid: var Table[Digest256, seq[DiskPackRecord]],
                          recordsAdded: var int): uint64 =
  let totalBytes = fdSizeChecked(fd)
  if int64(startOff) >= totalBytes:
    return startOff
  let tailLen = int(totalBytes - int64(startOff))
  let buf = preadExactFd(fd, int64(startOff), tailLen)
  var pOff = 0
  while pOff < buf.len:
    if pOff + PackMinRecordBytes > buf.len:
      break
    if buf[pOff + 0] != byte(ord('R')) or buf[pOff + 1] != byte(ord('P')) or
       buf[pOff + 2] != byte(ord('K')) or buf[pOff + 3] != byte(ord('1')):
      break
    let kind = buf[pOff + 4]
    if kind notin PackKinds:
      break
    var pos = pOff + 5
    var uncompU32, payLenU32: uint32
    if not readU32BE(buf, pos, uncompU32): break
    if not readU32BE(buf, pos, payLenU32): break
    if int64(uncompU32) > MaxSlabPayloadBytes or int64(payLenU32) > MaxSlabPayloadBytes:
      break
    let payLen = int(payLenU32)
    let recTotal = PackHeaderBytes + payLen + RecordTagBytes
    if pOff + recTotal > buf.len:
      break
    var recOid, baseOid: Digest256
    if not readBytesFixed[32](buf, pos, recOid): break
    if not readBytesFixed[32](buf, pos, baseOid): break
    let expectedTag = computeTag16(buf.toOpenArray(pOff, pOff + PackHeaderBytes + payLen - 1))
    var gotTag: array[16, byte]
    var tagPos = pOff + PackHeaderBytes + payLen
    if not readBytesFixed[16](buf, tagPos, gotTag) or gotTag != expectedTag:
      if isFramedKind(kind):
        raiseDiskCorruption("Checksum mismatch in complete framed slab record at " &
                            $segId & ":" & $(startOff + uint64(pOff)))
      break

    var body = newSeq[byte](payLen)
    for i in 0 ..< payLen:
      body[i] = buf[pOff + PackHeaderBytes + i]

    let absOff = startOff + uint64(pOff)
    let rec = DiskPackRecord(
      segId: segId,
      offset: absOff,
      endOffset: absOff + uint64(recTotal),
      kind: kind,
      uncompressedLen: int(uncompU32),
      payloadLen: payLen,
      gitBlobOid: recOid,
      baseBlobOid: baseOid,
      rawOrDeltaBytes: body
    )
    packByLoc[(segId, absOff)] = rec
    rawRecordsByOid.mgetOrPut(recOid, @[]).add(rec)
    inc recordsAdded
    pOff += recTotal
  startOff + uint64(pOff)

type ScanResolve = enum
  srOk
  srMissingBase ## intact delta record whose base is gone (stale garbage, or a GC-dropped record)
  srInvalid

proc resolveScannedPackObject(rec: DiskPackRecord,
                              recordsByOid: Table[Digest256, seq[DiskPackRecord]],
                              loadBase: proc(oid: Digest256, outBytes: var seq[byte]): bool,
                              resolvedCache: var Table[Digest256, seq[byte]],
                              visiting: var HashSet[Digest256]): ScanResolve =
  # Verify every copy, not just the first record for an oid.
  # The record kind fixes the hash namespace of its id.
  let fullKind = fullKindOf(rec.kind)
  if (fullKind >= PackKindSha1Blob) != isSha1Key(rec.gitBlobOid):
    return srInvalid
  var decoded: seq[byte]
  if not decodePackPayload(rec.kind, rec.uncompressedLen, rec.rawOrDeltaBytes, decoded):
    return srInvalid
  var body: seq[byte]
  if isDeltaKind(rec.kind):
    var baseBytes: seq[byte]
    var haveBase = false
    if rec.baseBlobOid in resolvedCache:
      baseBytes = resolvedCache[rec.baseBlobOid]
      haveBase = true
    elif rec.baseBlobOid notin visiting and visiting.len < MaxGitDeltaChainDepth:
      visiting.incl(rec.gitBlobOid)
      # Newest record first; any copy that reconstructs the content will do (it is hash-checked).
      let candidates = recordsByOid.getOrDefault(rec.baseBlobOid)
      for i in countdown(candidates.high, 0):
        if resolveScannedPackObject(candidates[i], recordsByOid, loadBase,
                                    resolvedCache, visiting) == srOk:
          baseBytes = resolvedCache[rec.baseBlobOid]
          haveBase = true
          break
      visiting.excl(rec.gitBlobOid)
    if not haveBase and loadBase != nil:
      haveBase = loadBase(rec.baseBlobOid, baseBytes)
    if not haveBase:
      return srMissingBase
    if not applyGitDelta(baseBytes, decoded, body, MaxSlabPayloadBytes):
      return srInvalid
  else:
    if not isZeroDigest(rec.baseBlobOid):
      return srInvalid
    body = decoded
  if body.len != rec.uncompressedLen:
    return srInvalid
  let tag =
    case fullKind
    of PackKindFullBase, PackKindSha1Blob: "blob"
    of PackKindFullGitTree, PackKindSha1Tree: "tree"
    else: "commit"
  if gitObjectKey(tag, body, isSha1Key(rec.gitBlobOid)).digest != rec.gitBlobOid:
    return srInvalid
  resolvedCache[rec.gitBlobOid] = body
  srOk

proc adjustSegCountersOnReclaim(segments: var Table[uint32, PackSegmentInfo],
                                packObjectLocs: var Table[Digest256, PackRecordMeta],
                                packBlobLocs: var Table[Digest256, PackSlabLoc],
                                memStore: RoCaosStore) =
  ## Drops the records of reclaimed objects, except those a surviving record still deltas against
  ## (transitively): these stay on disk, counted and evacuated like any other record.
  var dead = initHashSet[Digest256]()
  for oid in packObjectLocs.keys:
    if (oid in memStore.gitObjects256 and memStore.gitObjects256[oid].lifecycle == olcReclaimed) or
       (oid in memStore.packBlobs and memStore.packBlobs[oid].lifecycle == olcReclaimed) or
       (oid notin memStore.gitObjects256 and oid notin memStore.packBlobs):
      ## The last case is the record of a refused (`mrStrict3Way` conflict) write.
      dead.incl(oid)
  var needed = initHashSet[Digest256]()
  for oid, meta in packObjectLocs:
    if oid in dead:
      continue
    var cur = meta
    while isDeltaKind(cur.rpkKind) and cur.baseOid in packObjectLocs and
          cur.baseOid notin needed:
      needed.incl(cur.baseOid)
      cur = packObjectLocs[cur.baseOid]
  memStore.ghostBases = dead * needed
  var deadOids: seq[Digest256]
  for oid, meta in packObjectLocs:
    if oid in dead and oid notin needed:
      deadOids.add(oid)
      if meta.segId in segments:
        var seg = segments[meta.segId]
        seg.nonReclaimedRecordCount = max(0, seg.nonReclaimedRecordCount - 1)
        seg.nonReclaimedRecordBytes = max(0'i64, seg.nonReclaimedRecordBytes - int64(meta.recBytes))
        segments[meta.segId] = seg
  for oid in deadOids:
    packObjectLocs.del(oid)
    packBlobLocs.del(oid)

proc attachPackRecord(segments: var Table[uint32, PackSegmentInfo],
                      packObjectLocs: var Table[Digest256, PackRecordMeta],
                      packBlobLocs: var Table[Digest256, PackSlabLoc],
                      oid: Digest256, meta: PackRecordMeta) =
  ## Makes `meta` the record of `oid`, moving the segment accounting off any older record.
  if oid in packObjectLocs:
    let prev = packObjectLocs[oid]
    if prev.segId == meta.segId and prev.offset == meta.offset:
      return
    if prev.segId in segments:
      var seg = segments[prev.segId]
      seg.nonReclaimedRecordCount = max(0, seg.nonReclaimedRecordCount - 1)
      seg.nonReclaimedRecordBytes = max(0'i64, seg.nonReclaimedRecordBytes - int64(prev.recBytes))
      segments[prev.segId] = seg
  packObjectLocs[oid] = meta
  packBlobLocs[oid] = (meta.segId, meta.offset)
  if meta.segId in segments:
    var seg = segments[meta.segId]
    inc seg.nonReclaimedRecordCount
    seg.nonReclaimedRecordBytes += int64(meta.recBytes)
    segments[meta.segId] = seg

func deltaSizeBucket(size: int): int =
  var n = size
  while n > 1 and result < DeltaSizeBuckets - 1:
    n = n shr 1
    inc result

func physicalDeltaDepth(locs: Table[Digest256, PackRecordMeta], oid: Digest256): int =
  ## Delta hops down to a full record, or `-1` if a record on the way is missing.
  var cur = oid
  while cur in locs and result <= MaxGitDeltaChainDepth:
    let meta = locs[cur]
    if not isDeltaKind(meta.rpkKind):
      return
    inc result
    cur = meta.baseOid
  -1

proc openExistingRdWrOrMinusOne(path: string): cint =
  let fd = posix.open(path.cstring, O_RDWR)
  if fd >= 0:
    return fd
  if errno == ENOENT:
    return cint(-1)
  raiseOSError(osLastError(), "Failed to open " & path)

proc fdHasValidPackRecordAfter(fd: cint, searchFrom: int64, totalBytes: int64): bool =
  ## Scans `fd` byte-by-byte from `max(0, searchFrom)` up to `totalBytes` in bounded `1 MiB`
  ## windows for any header- and 128-bit-tag-valid `RPK1` record. Distinguishes mid-segment /
  ## earlier-segment corruption from an actual torn tail record without allocating full segments.
  const WindowStride = 1024 * 1024
  let startPos = max(0'i64, searchFrom)
  if fd < 0 or startPos >= totalBytes or (totalBytes - startPos) < int64(PackMinRecordBytes):
    return false
  var winStart = startPos
  let lastValidStart = totalBytes - int64(PackMinRecordBytes)
  while winStart <= lastValidStart:
    let winLen = int(min(int64(WindowStride + PackMinRecordBytes - 1), totalBytes - winStart))
    let buf = preadExactFd(fd, winStart, winLen)
    if buf.len < PackMinRecordBytes:
      return false
    let maxOff = min(WindowStride - 1, buf.len - PackMinRecordBytes)
    var off = 0
    while off <= maxOff:
      if buf[off] != byte(ord('R')) or buf[off + 1] != byte(ord('P')) or
         buf[off + 2] != byte(ord('K')) or buf[off + 3] != byte(ord('1')):
        inc off
        continue
      let kind = buf[off + 4]
      if kind notin PackKinds:
        inc off
        continue
      var pos = off + 5
      var uncompU32, payLenU32: uint32
      if (not readU32BE(buf, pos, uncompU32)) or
         (not readU32BE(buf, pos, payLenU32)) or
         int64(uncompU32) > MaxSlabPayloadBytes or
         int64(payLenU32) > MaxSlabPayloadBytes:
        inc off
        continue
      let payLen = int(payLenU32)
      let recTotal = PackHeaderBytes + payLen + RecordTagBytes
      let absOff = winStart + int64(off)
      if absOff + int64(recTotal) > totalBytes:
        inc off
        continue
      if off + recTotal <= buf.len:
        let expectedTag = computeTag16(buf.toOpenArray(off, off + PackHeaderBytes + payLen - 1))
        var gotTag: array[16, byte]
        var tagPos = off + PackHeaderBytes + payLen
        if readBytesFixed[16](buf, tagPos, gotTag) and gotTag == expectedTag:
          return true
      else:
        let fullRec = preadExactFd(fd, absOff, recTotal)
        if fullRec.len == recTotal:
          let expectedTag = computeTag16(fullRec.toOpenArray(0, PackHeaderBytes + payLen - 1))
          var gotTag: array[16, byte]
          var tagPos = PackHeaderBytes + payLen
          if readBytesFixed[16](fullRec, tagPos, gotTag) and gotTag == expectedTag:
            return true
      inc off
    winStart += int64(WindowStride)
  false

proc hasValidCellCommitAfter(cells: openArray[RoCaosCell], searchFromIdx: int): bool =
  ## Scans `cells[searchFromIdx .. ^1]` for any valid standalone cell or verified `(1 + m)`
  ## multi-cell commit group. Orphan `ckDataContinuation` cells from a torn trailing multi-cell
  ## commit are skipped so genuine tail tears still roll back cleanly.
  var idx = max(0, searchFromIdx)
  while idx < cells.len:
    if isZeroPadCell(cells[idx]):
      inc idx
      continue
    let info = inspectCell(cells[idx])
    if (not info.validAlphabet) or (not info.integrityOk):
      inc idx
      continue
    case info.kind
    of ckDataContinuation, ckCorruptOrUnknown:
      inc idx
    of ckProtectedInline, ckWideInline, ckArgTreeInline:
      if info.standaloneVerified:
        return true
      inc idx
    of ckSisSeal, ckMergeConflict:
      return true
    of ckHeadPointer:
      if info.theta[0] == ThetaHeadExternalRef:
        return true
      elif info.trailingDataCells == 0:
        if info.standaloneVerified:
          return true
        inc idx
      else:
        let m = info.trailingDataCells
        if idx + m < cells.len:
          let grpScan = scanAndUnpackCells(cells.toOpenArray(idx, idx + m))
          if grpScan.commits.len == 1 and grpScan.corruptedCellIndices.len == 0 and
             grpScan.orphanDataCellIndices.len == 0 and grpScan.commits[0].commitVerified and
             grpScan.commits[0].rawCells.len == 1 + m:
            return true
        inc idx
  false

proc openRoCaosDiskStore*(dir: string,
                          graceEpochs: int = 2,
                          ringKind: RingModulusKind = rmkCunningham65521,
                          syncEveryCommit: bool = true,
                          maxSegmentBytes: int64 = DefaultMaxSegmentBytes,
                          snapshotEveryWalFrames: int = 0,
                          maxWalSegmentBytes: int64 = DefaultMaxWalSegmentBytes): RoCaosDiskStore =
  ## Opens (or creates) a rolling-segment `RoCaosDiskStore` in `dir`:
  ##   - Fast path (`index.snap` present & valid): restores in-memory index directly from `RIS1`
  ##     snapshot without reading or re-hashing historical slab bytes, scanning & replaying ONLY
  ##     post-snapshot tail records (`O(tail)` startup).
  ##   - Fallback / Cold path: scans `pack_delta.<seg>.slab`, `cells.slab`, and `handles.wal` from
  ##     byte `0`, truncating any power-cut torn tails, completing any WAL-committed unlinks,
  ##     removing uncommitted orphan future segments, and auditing 100% dependency closure.
  let clampedMaxSeg = max(MinMaxSegmentBytes, maxSegmentBytes)
  if not dirExists(dir):
    createDir(dir)

  # Before anything is read or changed. Released by `close`, or here when the open fails.
  let lock = acquireWriterLock(dir)
  var openSucceeded = false
  defer:
    if not openSucceeded:
      if lock.created: ## a refused open leaves the directory as it found it
        discard posix.unlink((dir / WriterLockFileName).cstring)
      discard c_flock(lock.fd, LOCK_UN)
      discard posix.close(lock.fd)

  # Discover existing `pack_delta.<seg>.slab` and stale `index.snap.tmp.*` files WITHOUT mutating
  # anything on disk prior to Phase 4 (so mid-file corruption refusal leaves 0 unlinks / 0 truncates).
  var staleTmpPaths: seq[string]
  var diskSegSizes = initTable[uint32, int64]()
  for kind, childPath in walkDir(dir):
    if kind == pcFile:
      let fname = extractFilename(childPath)
      if fname.startsWith(IndexSnapshotTmpPrefix) or fname.startsWith(CellsSlabTmpPrefix):
        staleTmpPaths.add(childPath)
      else:
        var sid: uint32
        if parsePackSegmentIdFromFileName(fname, sid):
          diskSegSizes[sid] = getFileSize(childPath)

  let cellsPath = dir / CellsSlabFileName
  let snapPath  = dir / IndexSnapshotFileName

  let createFlags = O_RDWR or O_CREAT
  var cellsFd = openExistingRdWrOrMinusOne(cellsPath)
  var wal: WalFiles
  var openSegFds = initTable[uint32, cint]()
  defer:
    if not openSucceeded:
      for _, sfd in openSegFds:
        if sfd >= 0: discard posix.close(sfd)
      for _, wfd in wal.fds:
        discard posix.close(wfd)
      if cellsFd >= 0: discard posix.close(cellsFd)

  var origWalBytes = 0'i64
  for kind, childPath in walkDir(dir):
    var id: uint32
    if kind == pcFile and parseWalSegmentIdFromFileName(extractFilename(childPath), id):
      let wfd = openExistingRdWrOrMinusOne(childPath)
      if wfd >= 0:
        wal.fds[id] = wfd
        wal.sizes[id] = fdSizeChecked(wfd)
        origWalBytes += wal.sizes[id]

  let origCellsBytes = if cellsFd >= 0: fdSizeChecked(cellsFd) else: 0'i64
  let hadSnapOnEntry = fileExists(snapPath)

  if wal.fds.len == 0 and (hadSnapOnEntry or origCellsBytes > 0'i64 or diskSegSizes.len > 0):
    raiseDiskCorruption("Missing handles.wal segments in non-empty RoCAOS store: " & dir)
  if cellsFd < 0 and (hadSnapOnEntry or origWalBytes > 0'i64 or diskSegSizes.len > 0):
    raiseDiskCorruption("Missing cells.slab in non-empty RoCAOS store: " & cellsPath)

  var report: DiskRecoveryReport
  var usedSnapshot = false
  var unlinkInvalidSnapInPhase4 = false
  var parsedSnap: ParsedIndexSnapshot
  var walBuf: seq[byte]
  var walChunks: seq[WalChunk]
  var activeWalScan: WalSegmentPreScan

  if hadSnapOnEntry:
    if tryDecodeAndValidateIndexSnapshot(dir, wal, origCellsBytes, diskSegSizes, parsedSnap,
                                         walBuf, walChunks, activeWalScan):
      usedSnapshot = true
      report.usedIndexSnapshot = true

  if not usedSnapshot:
    # Cold byte-0 open or snapshot fallback: read full `handles.wal`, check mid-WAL corruption,
    # and verify that EVERY WAL-committed non-unlinked sealed segment is present on disk BEFORE
    # unlinking `index.snap` or running any Phase 4 truncation (`design/caos-store-and-gc.md:83`).
    # Byte-`0` replay needs the whole history: the legacy `handles.wal`, or a segment `1` that
    # never had a predecessor. Once older segments are pruned only `index.snap` holds them.
    var firstId = high(uint32)
    for id in wal.sizes.keys: firstId = min(firstId, id)
    if wal.sizes.len > 0:
      checkNoDiskCorruption(
        firstId == 0'u32 or (firstId == 1'u32 and not startsWithSegmentHeader(wal, 1'u32)),
        "Older WAL segments were pruned behind index.snap, which is missing or damaged: " & dir)
      readWalChunks(wal, firstId, 0, walBuf, walChunks)
      if hadSnapOnEntry and validWalFrameLen(walBuf, 0) == 0:
        var hasData = origCellsBytes > 0'i64
        for size in diskSegSizes.values: hasData = hasData or size > 0'i64
        checkNoDiskCorruption(not hasData,
          "index.snap is damaged and no leading WAL frame survives to rebuild from: " & dir)
    activeWalScan = preScanWalSegments(walBuf)
    verifyCommittedSegmentsPresentOnDisk(activeWalScan, diskSegSizes, checkSeg1 = true)
    if hadSnapOnEntry:
      unlinkInvalidSnapInPhase4 = true
      report.snapshotFallbackUsed = true

  # Open all existing segment files on disk read-write without creating new files before Phase 4
  var existingSegIds: seq[uint32]
  for sid in diskSegSizes.keys:
    existingSegIds.add(sid)
  existingSegIds.sort()
  for sid in existingSegIds:
    if sid notin openSegFds:
      let sPath = packSegmentPath(dir, sid)
      let sfd = posix.open(sPath.cstring, O_RDWR)
      if sfd < 0:
        raiseOSError(osLastError(), "Failed to open segment " & sPath)
      openSegFds[sid] = sfd

  # Build temporary `ds` handle early so snapshot lazy loaders work during tail delta resolution!
  new(result)
  result.dir = dir
  result.cellsPath = cellsPath
  result.snapPath = snapPath
  result.cellsFd = cellsFd
  result.walFd = -1
  result.lockFd = -1
  result.maxWalSegmentBytes = max(MinMaxWalSegmentBytes, maxWalSegmentBytes)
  result.isOpen = true
  result.syncEveryCommit = syncEveryCommit
  result.snapshotEveryWalFrames = max(0, snapshotEveryWalFrames)

  var memStore: RoCaosStore
  var segments: Table[uint32, PackSegmentInfo]
  template packObjectLocs: untyped = result.packObjectLocs
  var packBlobLocs: Table[Digest256, PackSlabLoc]
  var canonicalCellSpans: Table[CanonicalC32, tuple[startIdx: uint64, count: uint16]]
  var coordPathMap: Table[tuple[handleId: string, coords: ArgTreeCoords5], string]

  var startWalOffset = 0'u64
  var startCellsIdx  = 0'u64
  var committedActiveSegId = 1'u32
  var committedActivePackOffset = 0'u64
  var committedCellsCount = 0'u64
  var configuredFromWal = false

  if usedSnapshot:
    memStore = parsedSnap.store
    segments = move(parsedSnap.segments)
    for sid, seg in segments.mpairs:
      if (not seg.unlinked) and sid in openSegFds:
        seg.fd = openSegFds[sid]
    packObjectLocs = move(parsedSnap.packObjectLocs)
    packBlobLocs = move(parsedSnap.packBlobLocs)
    canonicalCellSpans = move(parsedSnap.canonicalCellSpans)
    coordPathMap = move(parsedSnap.coordPathMap)
    result.maxSegmentBytes = parsedSnap.maxSegmentBytes
    result.segmentsUnlinkedTotal = parsedSnap.segmentsUnlinkedTotal
    startWalOffset = parsedSnap.snapWalOffset
    startCellsIdx  = parsedSnap.snapCellsCount
    committedActiveSegId = parsedSnap.activeSegId
    committedActivePackOffset = segments[committedActiveSegId].committedBytes
    committedCellsCount = parsedSnap.snapCellsCount
    configuredFromWal = true

    result.store = memStore
    result.segments = segments
    result.cellsEndCount = uint64(origCellsBytes div int64(CellBytes))
    result.attachLazyLoaders()
  else:
    memStore = newRoCaosStore(graceEpochs = graceEpochs, ringKind = ringKind)
    segments = initTable[uint32, PackSegmentInfo]()
    let fd1 = if 1'u32 in openSegFds: openSegFds[1'u32] else: cint(-1)
    segments[1'u32] = PackSegmentInfo(
      segId: 1'u32,
      fd: fd1,
      committedBytes: 0'u64,
      queuedEndOffset: 0'u64,
      sealed: false,
      unlinked: false
    )
    packObjectLocs = initTable[Digest256, PackRecordMeta]()
    packBlobLocs = initTable[Digest256, PackSlabLoc]()
    canonicalCellSpans = initTable[CanonicalC32, tuple[startIdx: uint64, count: uint16]]()
    coordPathMap = initTable[tuple[handleId: string, coords: ArgTreeCoords5], string]()
    result.maxSegmentBytes = clampedMaxSeg
    result.store = memStore
    result.segments = segments
    result.attachLazyLoaders()

  # --- Phase 1: Scan `pack_delta.<seg>.slab` records strictly AFTER snapshot watermarks ---
  var packByLoc = initTable[PackSlabLoc, DiskPackRecord]()
  var rawRecordsByOid = initTable[Digest256, seq[DiskPackRecord]]()
  var validSegLen = initTable[uint32, uint64]()

  for sid in existingSegIds:
    if usedSnapshot:
      if sid in segments and segments[sid].unlinked:
        validSegLen[sid] = 0'u64
        continue
      if sid < committedActiveSegId:
        validSegLen[sid] = segments[sid].committedBytes
        continue
      let scanStart =
        if sid == committedActiveSegId: committedActivePackOffset
        else: 0'u64
      validSegLen[sid] = scanPackSegmentRange(
        sid, openSegFds[sid], scanStart, packByLoc, rawRecordsByOid, report.packRecordsValid
      )
    else:
      validSegLen[sid] = scanPackSegmentRange(
        sid, openSegFds[sid], 0'u64, packByLoc, rawRecordsByOid, report.packRecordsValid
      )

  # Cross-segment content & delta verification pass over newly scanned records
  var resolvedPackBytes = initTable[Digest256, seq[byte]]()
  var invalidLocs: seq[PackSlabLoc]
  let openDs = result
  var loadBase: proc(oid: Digest256, outBytes: var seq[byte]): bool
  if usedSnapshot:
    loadBase = proc(oid: Digest256, outBytes: var seq[byte]): bool =
      if oid in openDs.packObjectLocs:
        let meta = openDs.packObjectLocs[oid]
        if openDs.readPackContent(meta.segId, meta.offset, oid, outBytes):
          return true
      openDs.store.resolveGitBlobBytes(oid, outBytes)
  for loc, rec in packByLoc:
    var visiting = initHashSet[Digest256]()
    if resolveScannedPackObject(rec, rawRecordsByOid, loadBase, resolvedPackBytes,
                                visiting) == srInvalid:
      if isFramedKind(rec.kind):
        raiseDiskCorruption("Invalid framed slab content at " & $rec.segId & ":" & $rec.offset)
      invalidLocs.add(loc)
      if rec.segId in validSegLen and rec.offset < validSegLen[rec.segId]:
        validSegLen[rec.segId] = rec.offset
  for loc in invalidLocs:
    packByLoc.del(loc)

  # Remove any records past clamped `validSegLen[sid]`
  var clampedLocs: seq[PackSlabLoc]
  for loc, rec in packByLoc:
    if rec.endOffset > validSegLen.getOrDefault(rec.segId, 0'u64):
      clampedLocs.add(loc)
  for loc in clampedLocs:
    packByLoc.del(loc)

  proc isSegKnownUnlinked(sid: uint32): bool =
    (sid in activeWalScan.unlinkedSegs) or (usedSnapshot and sid in segments and segments[sid].unlinked)

  # Refuse to start (`RoCaosCorruptionError`) if a corrupt byte in any scanned `pack_delta.<sid>.slab`
  # is followed by any valid `RPK1` record later in the SAME segment OR in any LATER non-unlinked segment.
  for sid in existingSegIds:
    if isSegKnownUnlinked(sid) or (usedSnapshot and sid < committedActiveSegId):
      continue
    let validEnd = int64(validSegLen.getOrDefault(sid, 0'u64))
    let totalSegLen = diskSegSizes[sid]
    if validEnd < totalSegLen:
      if fdHasValidPackRecordAfter(openSegFds[sid], validEnd + 1'i64, totalSegLen):
        raiseDiskCorruption(
          "Mid-file corruption in " & packSegmentFileName(sid) &
          ": valid RPK1 record follows corrupt byte at offset " & $validEnd
        )
      for laterSid in existingSegIds:
        if laterSid > sid and (not isSegKnownUnlinked(laterSid)):
          if fdHasValidPackRecordAfter(openSegFds[laterSid], 0'i64, diskSegSizes[laterSid]):
            raiseDiskCorruption(
              "Mid-store pack corruption in " & packSegmentFileName(sid) & " at offset " & $validEnd &
              " followed by valid RPK1 records in later segment " & packSegmentFileName(laterSid)
            )

  if not usedSnapshot:
    var maxPopulatedSid = 0'u32
    for sid in existingSegIds:
      if (not isSegKnownUnlinked(sid)) and
         (validSegLen.getOrDefault(sid, 0'u64) > 0'u64 or
          fdHasValidPackRecordAfter(openSegFds[sid], 0'i64, diskSegSizes[sid])):
        if sid > maxPopulatedSid:
          maxPopulatedSid = sid
    if maxPopulatedSid >= 2'u32:
      for prevSid in 1'u32 ..< maxPopulatedSid:
        if (not isSegKnownUnlinked(prevSid)) and validSegLen.getOrDefault(prevSid, 0'u64) == 0'u64:
          raiseDiskCorruption(
            "Missing or wiped earlier pack segment " & packSegmentFileName(prevSid) &
            " before populated later segment " & packSegmentFileName(maxPopulatedSid)
          )

  # Refuse to start (`RoCaosCorruptionError`) if any WAL-committed non-unlinked sealed segment suffered
  # `RPK1` corruption/truncation below its committed `sealedBytes` (`design/caos-store-and-gc.md:83`)
  for sid, reqBytes in activeWalScan.sealedSegBytes:
    if sid notin activeWalScan.unlinkedSegs and sid in validSegLen:
      checkNoDiskCorruption(
        validSegLen[sid] >= reqBytes,
        "Corrupted committed sealed pack segment " & packSegmentFileName(sid)
      )

  # --- Phase 2: Scan & Verify `cells.slab` strictly from `startCellsIdx` ---
  let fullCellsOnDisk = int(origCellsBytes div int64(CellBytes))
  let tailCellCapacity = max(0, fullCellsOnDisk - int(startCellsIdx))
  let tailCells = mmapReadCellsFileRange(cellsPath, int(startCellsIdx), tailCellCapacity)

  var relIdx = 0
  while relIdx < tailCells.len:
    if isZeroPadCell(tailCells[relIdx]):
      inc relIdx
      continue
    let info = inspectCell(tailCells[relIdx])
    if (not info.validAlphabet) or (not info.integrityOk):
      break
    case info.kind
    of ckDataContinuation, ckCorruptOrUnknown:
      break
    of ckProtectedInline, ckWideInline, ckArgTreeInline:
      if not info.standaloneVerified:
        break
      inc relIdx
    of ckSisSeal, ckMergeConflict:
      inc relIdx
    of ckHeadPointer:
      if info.theta[0] == ThetaHeadExternalRef:
        inc relIdx
      elif info.trailingDataCells == 0:
        if not info.standaloneVerified:
          break
        inc relIdx
      else:
        let m = info.trailingDataCells
        if relIdx + m >= tailCells.len:
          break
        let grpScan = scanAndUnpackCells(tailCells.toOpenArray(relIdx, relIdx + m))
        if grpScan.commits.len != 1 or grpScan.corruptedCellIndices.len != 0 or
           grpScan.orphanDataCellIndices.len != 0 or (not grpScan.commits[0].commitVerified) or
           grpScan.commits[0].rawCells.len != 1 + m:
          break
        relIdx += 1 + m

  if relIdx < tailCells.len and hasValidCellCommitAfter(tailCells, relIdx + 1):
    let badCellAbs = startCellsIdx + uint64(relIdx)
    raiseDiskCorruption(
      "Mid-file corruption in cells.slab: valid cell commit follows corrupt cell at index " &
      $badCellAbs & " (byte offset " & $(int64(badCellAbs) * int64(CellBytes)) & ")"
    )

  let validCellsCount = startCellsIdx + uint64(relIdx)
  report.cellsValid = int(validCellsCount)
  let dsForReplay = result

  proc getReplayCell(absCellIdx: uint64): RoCaosCell =
    if absCellIdx >= startCellsIdx:
      return tailCells[int(absCellIdx - startCellsIdx)]
    dsForReplay.preadCellAt(absCellIdx)

  # --- Phase 3: Scan, Cross-Check & Replay `handles.wal` from `startWalOffset` ---
  let futureUnlinkedSegs = activeWalScan.unlinkedSegs
  var replayedUnlinks = initHashSet[uint32]()

  var wOff = 0
  var stoppedOnSlabShortage = false
  var stoppedOnCorruptOnDiskSlab = false
  var stoppedFrameWasTagValid = false
  var stoppedFrameRecTotal = 0
  while wOff < walBuf.len:
    stoppedFrameWasTagValid = false
    stoppedFrameRecTotal = 0
    if wOff + WalMinRecordBytes > walBuf.len:
      break
    if walBuf[wOff + 0] != byte(ord('R')) or walBuf[wOff + 1] != byte(ord('W')) or
       walBuf[wOff + 2] != byte(ord('L')) or walBuf[wOff + 3] != byte(ord('1')):
      break
    var hdrPos = wOff + 4
    var bodyLenU32: uint32
    if not readU32BE(walBuf, hdrPos, bodyLenU32): break
    if int(bodyLenU32) < WalCommonBodyHeaderBytes or int64(bodyLenU32) > MaxSlabPayloadBytes:
      break
    let bodyLen = int(bodyLenU32)
    let recTotal = WalHeaderBytes + bodyLen + RecordTagBytes
    if wOff + recTotal > walBuf.len:
      break

    let expectedTag = computeTag16(walBuf.toOpenArray(wOff, wOff + WalHeaderBytes + bodyLen - 1))
    var gotTag: array[16, byte]
    var tagPos = wOff + WalHeaderBytes + bodyLen
    if not readBytesFixed[16](walBuf, tagPos, gotTag) or gotTag != expectedTag:
      break

    stoppedFrameWasTagValid = true
    stoppedFrameRecTotal = recTotal

    var pos = wOff + WalHeaderBytes
    let bodyEnd = pos + bodyLen
    let opByte = walBuf[pos]; inc pos
    if opByte > uint8(ord(high(WalOpKind))): break
    let op = WalOpKind(opByte)

    let rkByte = walBuf[pos]; inc pos
    if rkByte > uint8(ord(high(RingModulusKind))): break
    let recRingKind = RingModulusKind(rkByte)

    if op == walSegmentHeader: ## verified by `readWalChunks`; changes no state
      wOff += recTotal
      continue

    var recGraceU16: uint16
    if not readU16BE(walBuf, pos, recGraceU16) or recGraceU16 == 0'u16: break

    var reqActiveSegId: uint32
    var reqPackEnd, reqCellsEnd: uint64
    if not readU32BE(walBuf, pos, reqActiveSegId) or reqActiveSegId == 0'u32: break
    if not readU64BE(walBuf, pos, reqPackEnd): break
    if not readU64BE(walBuf, pos, reqCellsEnd): break

    if reqCellsEnd < committedCellsCount:
      break
    if reqCellsEnd > validCellsCount:
      stoppedOnSlabShortage = true
      if origCellsBytes >= int64(reqCellsEnd) * int64(CellBytes):
        stoppedOnCorruptOnDiskSlab = true
      break

    if op != walRollPackSegment:
      if reqActiveSegId != committedActiveSegId or reqPackEnd < committedActivePackOffset:
        break
      let segIsUnlinkedLater = (reqActiveSegId in futureUnlinkedSegs) and (reqActiveSegId notin openSegFds)
      if not segIsUnlinkedLater:
        if reqActiveSegId notin validSegLen or reqPackEnd > validSegLen[reqActiveSegId]:
          stoppedOnSlabShortage = true
          if (reqPackEnd > 0'u64 and reqActiveSegId notin openSegFds) or
             diskSegSizes.getOrDefault(reqActiveSegId, -1'i64) >= int64(reqPackEnd):
            stoppedOnCorruptOnDiskSlab = true
          break

    if not configuredFromWal:
      memStore = newRoCaosStore(graceEpochs = int(recGraceU16), ringKind = recRingKind)
      result.store = memStore
      result.attachLazyLoaders()
      configuredFromWal = true

    if usedSnapshot and result.segments.len == 0:
      result.segments = segments

    var replayOk = false
    case op
    of walSegmentHeader:
      discard # skipped above
    of walRollPackSegment:
      var sealedSegId, newSegId: uint32
      var sealedBytes: uint64
      if readU32BE(walBuf, pos, sealedSegId) and
         readU64BE(walBuf, pos, sealedBytes) and
         readU32BE(walBuf, pos, newSegId) and pos == bodyEnd:
        if sealedSegId == committedActiveSegId and
           newSegId == sealedSegId + 1'u32 and
           reqActiveSegId == newSegId and reqPackEnd == 0'u64 and
           sealedBytes >= committedActivePackOffset:
          let oldUnlinkedLater = (sealedSegId in futureUnlinkedSegs) and (sealedSegId notin openSegFds)
          let newUnlinkedLater = (newSegId in futureUnlinkedSegs) and (newSegId notin openSegFds)
          let oldLenOk = oldUnlinkedLater or
                         (sealedSegId in validSegLen and sealedBytes <= validSegLen[sealedSegId])
          let newExistsOk = newUnlinkedLater or (newSegId in openSegFds)
          if not (oldLenOk and newExistsOk):
            stoppedOnSlabShortage = true
            if (not newExistsOk) or
               diskSegSizes.getOrDefault(sealedSegId, -1'i64) >= int64(sealedBytes):
              stoppedOnCorruptOnDiskSlab = true
            break
          if oldLenOk and newExistsOk:
            var oldSeg = segments.getOrDefault(sealedSegId, PackSegmentInfo(segId: sealedSegId, fd: -1))
            oldSeg.sealed = true
            oldSeg.committedBytes = sealedBytes
            oldSeg.queuedEndOffset = sealedBytes
            segments[sealedSegId] = oldSeg

            let nfd = if newSegId in openSegFds: openSegFds[newSegId] else: cint(-1)
            segments[newSegId] = PackSegmentInfo(
              segId: newSegId,
              fd: nfd,
              committedBytes: 0'u64,
              queuedEndOffset: 0'u64,
              sealed: false,
              unlinked: false
            )
            result.segments = segments
            committedActiveSegId = newSegId
            committedActivePackOffset = 0'u64
            replayOk = true

    of walUnlinkPackSegment:
      var uSegId: uint32
      if readU32BE(walBuf, pos, uSegId) and pos == bodyEnd:
        if uSegId in segments and uSegId < committedActiveSegId and segments[uSegId].sealed:
          var seg = segments[uSegId]
          seg.unlinked = true
          seg.nonReclaimedRecordCount = 0
          seg.nonReclaimedRecordBytes = 0'i64
          segments[uSegId] = seg
          result.segments = segments
          replayedUnlinks.incl(uSegId)
          inc result.segmentsUnlinkedTotal
          replayOk = true

    of walEvacuatePackSegment:
      var oldSegId, countU32: uint32
      if readU32BE(walBuf, pos, oldSegId) and readU32BE(walBuf, pos, countU32):
        if oldSegId in segments and oldSegId < committedActiveSegId and segments[oldSegId].sealed:
          var entriesOk = true
          type RemapItem = tuple[oid: Digest256, dstSeg: uint32, dstOff: uint64, recBytes: int,
                                 rkind: uint8, uncompLen: int, baseOid: Digest256]
          var items = newSeqOfCap[RemapItem](int(countU32))
          for _ in 0'u32 ..< countU32:
            var oid, baseOid: Digest256
            var dstSeg, recBytesU32, uncompU32: uint32
            var dstOff: uint64
            if not readBytesFixed[32](walBuf, pos, oid): entriesOk = false; break
            if not readU32BE(walBuf, pos, dstSeg): entriesOk = false; break
            if not readU64BE(walBuf, pos, dstOff): entriesOk = false; break
            if not readU32BE(walBuf, pos, recBytesU32): entriesOk = false; break
            if pos >= bodyEnd: entriesOk = false; break
            let rkind = walBuf[pos]; inc pos
            if not readU32BE(walBuf, pos, uncompU32): entriesOk = false; break
            if not readBytesFixed[32](walBuf, pos, baseOid): entriesOk = false; break
            let dstUnlinkedLater = (dstSeg in futureUnlinkedSegs) and (dstSeg notin openSegFds)
            if not dstUnlinkedLater:
              if (dstSeg, dstOff) notin packByLoc or packByLoc[(dstSeg, dstOff)].gitBlobOid != oid:
                entriesOk = false
                break
            items.add((oid, dstSeg, dstOff, int(recBytesU32), rkind, int(uncompU32), baseOid))
          if entriesOk and pos == bodyEnd:
            for it in items:
              let isLive =
                (it.oid in memStore.gitObjects256 and memStore.gitObjects256[it.oid].lifecycle != olcReclaimed) or
                (it.oid in memStore.packBlobs and memStore.packBlobs[it.oid].lifecycle != olcReclaimed)
              if isLive or it.oid in packObjectLocs:
                if it.oid in packObjectLocs:
                  let prev = packObjectLocs[it.oid]
                  if prev.segId in segments:
                    var pseg = segments[prev.segId]
                    pseg.nonReclaimedRecordCount = max(0, pseg.nonReclaimedRecordCount - 1)
                    pseg.nonReclaimedRecordBytes = max(0'i64, pseg.nonReclaimedRecordBytes - int64(prev.recBytes))
                    segments[prev.segId] = pseg
                packObjectLocs[it.oid] = PackRecordMeta(
                  segId: it.dstSeg,
                  offset: it.dstOff,
                  recBytes: it.recBytes,
                  rpkKind: it.rkind,
                  uncompressedLen: it.uncompLen,
                  baseOid: it.baseOid
                )
                packBlobLocs[it.oid] = (it.dstSeg, it.dstOff)
                memStore.setPackBlobDiskLoc(it.oid, it.dstSeg, it.dstOff)
                if it.dstSeg in segments:
                  var nseg = segments[it.dstSeg]
                  inc nseg.nonReclaimedRecordCount
                  nseg.nonReclaimedRecordBytes += int64(it.recBytes)
                  segments[it.dstSeg] = nseg

            var oseg = segments[oldSegId]
            oseg.unlinked = true
            oseg.nonReclaimedRecordCount = 0
            oseg.nonReclaimedRecordBytes = 0'i64
            segments[oldSegId] = oseg
            result.segments = segments
            replayedUnlinks.incl(oldSegId)
            inc result.segmentsUnlinkedTotal
            replayOk = true

    of walRegisterHandle:
      if pos + 5 <= bodyEnd:
        let redByte = walBuf[pos]; inc pos
        var ownerAcl: uint32
        var handleId: string
        if redByte <= uint8(ord(high(MergeReducerKind))) and
           readU32BE(walBuf, pos, ownerAcl) and
           readString16(walBuf, pos, handleId) and pos == bodyEnd:
          if handleId notin memStore.handles:
            discard memStore.registerHandle(handleId, MergeReducerKind(redByte), ownerAcl)
            replayOk = true

    of walPutEntry:
      if pos + 1 <= bodyEnd:
        let subByte = walBuf[pos]; inc pos
        if subByte <= uint8(ord(high(WalPutSubKind))):
          let subKind = WalPutSubKind(subByte)
          case subKind
          of wpskApplyCellCommit:
            var handleId, path: string
            var cellStartIdx, hlcTick: uint64
            var cellCount: uint16
            var flagsByte, claimedRedByte: uint8
            var ingressIp: OverlayIPv6
            var expParent: CanonicalC32
            var rotatedHead: RoCaosCell
            var uvTargetOid, uvPayloadDig: Digest256
            var uvUncompU32: uint32
            if readString16(walBuf, pos, handleId) and
               readString16(walBuf, pos, path) and
               readU64BE(walBuf, pos, cellStartIdx) and
               readU16BE(walBuf, pos, cellCount) and
               readU64BE(walBuf, pos, hlcTick) and
               pos + 2 <= bodyEnd:
              flagsByte = walBuf[pos]; inc pos
              claimedRedByte = walBuf[pos]; inc pos
              let sealIp = (flagsByte and 0x01'u8) != 0'u8
              let checkRed = (flagsByte and 0x02'u8) != 0'u8
              let hasExpParent = (flagsByte and 0x04'u8) != 0'u8
              let hasRotHead = (flagsByte and 0x08'u8) != 0'u8
              let expectConflict = (flagsByte and 0x10'u8) != 0'u8
              let hasUvMeta = (flagsByte and 0x20'u8) != 0'u8
              var fieldsOk = claimedRedByte <= uint8(ord(high(MergeReducerKind)))
              if fieldsOk and sealIp:
                fieldsOk = readBytesFixed[16](walBuf, pos, ingressIp)
              if fieldsOk and hasExpParent:
                fieldsOk = readBytesFixed[32](walBuf, pos, expParent)
              if fieldsOk and hasRotHead:
                fieldsOk = readCell64(walBuf, pos, rotatedHead)
              if fieldsOk and hasUvMeta:
                fieldsOk = readBytesFixed[32](walBuf, pos, uvTargetOid) and
                           readBytesFixed[32](walBuf, pos, uvPayloadDig) and
                           readU32BE(walBuf, pos, uvUncompU32)
              let totalSpan = uint64(cellCount) + (if expectConflict: 1'u64 else: 0'u64)
              if fieldsOk and pos == bodyEnd and handleId in memStore.handles and
                 cellCount >= 1'u16 and cellCount <= uint16(MaxCellsPerPacket) and
                 cellStartIdx <= reqCellsEnd and totalSpan <= reqCellsEnd - cellStartIdx:
                var slice = newSeq[RoCaosCell](int(cellCount))
                for k in 0 ..< int(cellCount):
                  slice[k] = getReplayCell(cellStartIdx + uint64(k))
                if hasRotHead:
                  let origC = canonicalC(slice[0])
                  let rotInfo = inspectCell(rotatedHead)
                  if rotInfo.validAlphabet and rotInfo.integrityOk and rotInfo.c == origC:
                    slice[0] = rotatedHead
                  else:
                    fieldsOk = false
                if fieldsOk:
                  let scan = scanAndUnpackCells(slice)
                  if scan.commits.len == 1 and scan.corruptedCellIndices.len == 0 and
                     scan.commits[0].commitVerified:
                    let cm = scan.commits[0]
                    var baseClosureOk = true
                    var useGhostUvBase = false
                    var dBase: Digest256
                    var dBytes: seq[byte]
                    if cm.headInfo.verb == uvDeltaPut:
                      var tmpBaseBytes: seq[byte]
                      if not decodeGitRefDeltaPayload(cm.payload, dBase, dBytes):
                        baseClosureOk = false
                      elif not memStore.resolveGitBlobBytes(dBase, tmpBaseBytes):
                        if hasUvMeta and dBase in memStore.packBlobs and
                           memStore.packBlobs[dBase].lifecycle != olcReclaimed:
                          useGhostUvBase = true
                        else:
                          baseClosureOk = false
                    if baseClosureOk:
                      let ar =
                        if useGhostUvBase:
                          memStore.applyGhostHistoricalUvDeltaForUnlinkedBase(
                            handleId = handleId,
                            path = path,
                            commit = cm,
                            deltaBaseOid = dBase,
                            targetGitBlobOid = uvTargetOid,
                            payloadDigest = uvPayloadDig,
                            uncompressedLen = int(uvUncompU32),
                            hlcTick = hlcTick,
                            claimedReducer = MergeReducerKind(claimedRedByte),
                            checkClaimedReducer = checkRed,
                            expectedParentC = expParent,
                            hasExpectedParent = hasExpParent,
                            ingressSrcIpv6 = ingressIp,
                            sealIngressIpv6 = sealIp
                          )
                        else:
                          memStore.applyCommitToHandle(
                            handleId = handleId,
                            commit = cm,
                            path = path,
                            hlcTick = hlcTick,
                            claimedReducer = MergeReducerKind(claimedRedByte),
                            checkClaimedReducer = checkRed,
                            expectedParentC = expParent,
                            hasExpectedParent = hasExpParent,
                            ingressSrcIpv6 = ingressIp,
                            sealIngressIpv6 = sealIp
                          )
                      if expectConflict:
                        if ar.conflictEmitted and
                           ar.conflictCell == getReplayCell(cellStartIdx + uint64(cellCount)):
                          replayOk = true
                      elif ar.ok:
                        let c = canonicalC(ar.appliedCell)
                        if c notin canonicalCellSpans:
                          canonicalCellSpans[c] = (cellStartIdx, cellCount)
                          memStore.setCanonicalCellDiskSpan(c, cellStartIdx, cellCount)
                        coordPathMap[(handleId, inspectCell(ar.appliedCell).argPath)] = path
                        replayOk = true

          of wpskBulkOrPackDelta:
            var handleId, path: string
            var packSegId, uncompU32, deltaLenU32: uint32
            var packRecOff, cellStartIdx, hlcTick: uint64
            var blobOid, payloadDigest, recBaseOid, explicitBaseOid: Digest256
            var argCoords: ArgTreeCoords5
            var dstIpv6: OverlayIPv6
            var flagsByte, claimedRedByte, rpkKindByte: uint8
            var expParent: CanonicalC32
            if readString16(walBuf, pos, handleId) and
               readString16(walBuf, pos, path) and
               readU32BE(walBuf, pos, packSegId) and
               readU64BE(walBuf, pos, packRecOff) and
               readU64BE(walBuf, pos, cellStartIdx) and
               readBytesFixed[32](walBuf, pos, blobOid) and
               readBytesFixed[32](walBuf, pos, payloadDigest) and
               readU32BE(walBuf, pos, uncompU32) and
               readU32BE(walBuf, pos, deltaLenU32) and
               pos + 1 <= bodyEnd:
              rpkKindByte = walBuf[pos]; inc pos
              if readBytesFixed[32](walBuf, pos, recBaseOid) and
                 readBytesFixed[5](walBuf, pos, argCoords) and
                 readBytesFixed[16](walBuf, pos, dstIpv6) and
                 readU64BE(walBuf, pos, hlcTick) and
                 pos + 2 <= bodyEnd:
                flagsByte = walBuf[pos]; inc pos
                claimedRedByte = walBuf[pos]; inc pos
                let preferInline = (flagsByte and 0x01'u8) != 0'u8
                let hasExplicitBase = (flagsByte and 0x02'u8) != 0'u8
                let checkRed = (flagsByte and 0x04'u8) != 0'u8
                let hasExpParent = (flagsByte and 0x08'u8) != 0'u8
                let expectConflict = (flagsByte and 0x10'u8) != 0'u8
                var fieldsOk = claimedRedByte <= uint8(ord(high(MergeReducerKind))) and
                               rpkKindByte in {PackKindFullBase, PackKindRefDelta}
                if fieldsOk and hasExplicitBase:
                  fieldsOk = readBytesFixed[32](walBuf, pos, explicitBaseOid)
                if fieldsOk and hasExpParent:
                  fieldsOk = readBytesFixed[32](walBuf, pos, expParent)

                let loc = (packSegId, packRecOff)
                let segUnlinkedLater = (packSegId in futureUnlinkedSegs) and (packSegId notin openSegFds)
                let segBoundOk =
                  (packSegId < reqActiveSegId) or
                  (packSegId == reqActiveSegId and packRecOff < reqPackEnd)

                if fieldsOk and pos == bodyEnd and handleId in memStore.handles and
                   cellStartIdx < reqCellsEnd and segBoundOk:
                  var haveFullBytes = false
                  var fullBytes: seq[byte]
                  # An intact record whose delta base has been dropped since is replayed like a
                  # record in an unlinked segment.
                  let recordStale = loc in packByLoc and packByLoc[loc].gitBlobOid == blobOid and
                                    blobOid notin resolvedPackBytes
                  if loc in packByLoc and packByLoc[loc].gitBlobOid == blobOid and blobOid in resolvedPackBytes:
                    fullBytes = resolvedPackBytes[blobOid]
                    haveFullBytes = true
                  elif blobOid in resolvedPackBytes and segUnlinkedLater:
                    fullBytes = resolvedPackBytes[blobOid]
                    haveFullBytes = true
                  elif (not segUnlinkedLater) and packSegId in segments and (not segments[packSegId].unlinked) and
                       blobOid in memStore.packBlobs and memStore.resolveGitBlobBytes(blobOid, fullBytes):
                    haveFullBytes = true

                  if expectConflict:
                    # A refused write only appends its conflict cell. Take that cell as logged:
                    # the refused bytes may sit in a segment that has been unlinked since, and
                    # they alone do not say which cell form the write would have used.
                    if memStore.replayRecordedConflict(handleId, getReplayCell(cellStartIdx)):
                      if blobOid notin packObjectLocs and loc in packByLoc and
                         packByLoc[loc].gitBlobOid == blobOid:
                        let drec = packByLoc[loc]
                        attachPackRecord(segments, packObjectLocs, packBlobLocs, blobOid,
                          PackRecordMeta(
                            segId: packSegId, offset: packRecOff,
                            recBytes: int(drec.endOffset - drec.offset), rpkKind: drec.kind,
                            uncompressedLen: drec.uncompressedLen, baseOid: drec.baseBlobOid))
                        result.segments = segments
                      replayOk = true
                  else:
                    let headCellOnDisk = getReplayCell(cellStartIdx)
                    if verifyHeadExternalCell(headCellOnDisk, 32'u16, blobOid):
                      if haveFullBytes:
                        var baseOk = true
                        if loc in packByLoc and packByLoc[loc].kind == PackKindRefDelta:
                          var tmpBase: seq[byte]
                          if not memStore.resolveGitBlobBytes(packByLoc[loc].baseBlobOid, tmpBase):
                            baseOk = false
                        if not baseOk:
                          # The target survived copy-forward, but its historical logical base
                          # may now be in an unlinked segment. Replay the logged mutation, then
                          # bind its surviving physical record (which can resolve independently).
                          let ar = memStore.applyGhostHistoricalBulkPutForUnlinkedSeg(
                            handleId, path, headCellOnDisk, blobOid, payloadDigest, int(uncompU32),
                            rpkKindByte == PackKindRefDelta, recBaseOid, int(deltaLenU32),
                            argCoords, hlcTick, MergeReducerKind(claimedRedByte), checkRed,
                            expParent, hasExpParent)
                          if ar.ok:
                            let drec = packByLoc[loc]
                            attachPackRecord(segments, packObjectLocs, packBlobLocs, blobOid,
                              PackRecordMeta(segId: packSegId, offset: packRecOff,
                                recBytes: int(drec.endOffset - drec.offset), rpkKind: drec.kind,
                                uncompressedLen: drec.uncompressedLen, baseOid: drec.baseBlobOid))
                            memStore.setPackBlobDiskLoc(blobOid, packSegId, packRecOff)
                            let c = canonicalC(ar.appliedCell)
                            if c notin canonicalCellSpans:
                              canonicalCellSpans[c] = (cellStartIdx, 1'u16)
                              memStore.setCanonicalCellDiskSpan(c, cellStartIdx, 1'u16)
                            coordPathMap[(handleId, argCoords)] = path
                            replayOk = true
                        else:
                          let ar = memStore.putBulkOrGitDeltaToHandle(
                            handleId = handleId,
                            path = path,
                            fullPayload = fullBytes,
                            argCoords = argCoords,
                            dstIpv6 = dstIpv6,
                            hlcTick = hlcTick,
                            preferArgTreeInline = preferInline,
                            explicitBaseOid = explicitBaseOid,
                            hasExplicitBase = hasExplicitBase,
                            claimedReducer = MergeReducerKind(claimedRedByte),
                            checkClaimedReducer = checkRed,
                            expectedParentC = expParent,
                            hasExpectedParent = hasExpParent
                          )
                          if ar.ok:
                            let c = canonicalC(ar.appliedCell)
                            if loc in packByLoc and packByLoc[loc].gitBlobOid == blobOid:
                              let drec = packByLoc[loc]
                              attachPackRecord(segments, packObjectLocs, packBlobLocs, blobOid,
                                PackRecordMeta(
                                  segId: packSegId, offset: packRecOff,
                                  recBytes: int(drec.endOffset - drec.offset), rpkKind: drec.kind,
                                  uncompressedLen: drec.uncompressedLen, baseOid: drec.baseBlobOid))
                              result.segments = segments
                            if blobOid in packObjectLocs:
                              let meta = packObjectLocs[blobOid]
                              memStore.setPackBlobDiskLoc(blobOid, meta.segId, meta.offset)
                            if c notin canonicalCellSpans:
                              canonicalCellSpans[c] = (cellStartIdx, 1'u16)
                              memStore.setCanonicalCellDiskSpan(c, cellStartIdx, 1'u16)
                            coordPathMap[(handleId, argCoords)] = path
                            replayOk = true
                      elif segUnlinkedLater or recordStale:
                        let ar = memStore.applyGhostHistoricalBulkPutForUnlinkedSeg(
                          handleId, path, headCellOnDisk, blobOid, payloadDigest, int(uncompU32),
                          rpkKindByte == PackKindRefDelta, recBaseOid, int(deltaLenU32),
                          argCoords, hlcTick, MergeReducerKind(claimedRedByte), checkRed,
                          expParent, hasExpParent
                        )
                        if ar.ok:
                          let c = canonicalC(ar.appliedCell)
                          let payLen = if rpkKindByte == PackKindRefDelta: int(deltaLenU32) else: int(uncompU32)
                          let rBytes = PackMinRecordBytes + payLen
                          if blobOid notin packObjectLocs or blobOid in memStore.ghostBases:
                            attachPackRecord(segments, packObjectLocs, packBlobLocs, blobOid,
                              PackRecordMeta(
                                segId: packSegId, offset: packRecOff, recBytes: rBytes,
                                rpkKind: rpkKindByte, uncompressedLen: int(uncompU32),
                                baseOid: recBaseOid))
                          if c notin canonicalCellSpans:
                            canonicalCellSpans[c] = (cellStartIdx, 1'u16)
                            memStore.setCanonicalCellDiskSpan(c, cellStartIdx, 1'u16)
                          coordPathMap[(handleId, argCoords)] = path
                          replayOk = true

          of wpskCurryMount:
            var dstId, baseId, overId, mountPrefix: string
            var mountLvlU16: uint16
            var shiftU32: uint32
            if readString16(walBuf, pos, dstId) and
               readString16(walBuf, pos, baseId) and
               readString16(walBuf, pos, overId) and
               readString16(walBuf, pos, mountPrefix) and
               readU16BE(walBuf, pos, mountLvlU16) and
               readU32BE(walBuf, pos, shiftU32) and pos == bodyEnd:
              if baseId in memStore.handles and overId in memStore.handles and int(mountLvlU16) in 0 .. 4:
                let hCurried = memStore.curryArgTreeHandles(
                  dstId, baseId, overId, mountPrefix, int(mountLvlU16), int(cast[int32](shiftU32))
                )
                for p, ent in hCurried.entries:
                  coordPathMap[(dstId, ent.argCoords)] = p
                replayOk = true

    of walDeleteEntry:
      var handleId, path: string
      if readString16(walBuf, pos, handleId) and
         readString16(walBuf, pos, path) and pos == bodyEnd:
        if handleId in memStore.handles:
          discard memStore.deleteHandleEntry(handleId, path)
          replayOk = true

    of walSealHandle:
      var handleId: string
      var sealCellIdx: uint64
      if readString16(walBuf, pos, handleId) and
         readU64BE(walBuf, pos, sealCellIdx) and pos == bodyEnd:
        if handleId in memStore.handles and sealCellIdx < reqCellsEnd:
          let h = memStore.handles[handleId]
          var tmpSolid = h.solidRing
          var previewDiffs: seq[RingDiffItem]
          for key, pd in h.pendingDiffs:
            if pd.hadAtLastSeal and pd.hasNow:
              if pd.digestAtLastSeal != pd.digestNow:
                previewDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
                previewDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
            elif pd.hadAtLastSeal and not pd.hasNow:
              previewDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
            elif (not pd.hadAtLastSeal) and pd.hasNow:
              previewDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
          applyNetDiffsToSolid(tmpSolid, previewDiffs)
          let expectedSeal = makeSealOrConflictCell(
            ThetaSealSis,
            reducerId = uint8(ord(h.pinnedReducer)),
            readerAcl = h.ownerAcl,
            sealMaterial = serializeSolidRing(tmpSolid),
            auxCheck16 = liquidRingCheck16(h.liquidRing),
            epochOrSyndrome = uint32(memStore.currentEpoch)
          )
          if expectedSeal == getReplayCell(sealCellIdx):
            let (replayedSeal, _) = memStore.sealHandle(handleId)
            doAssert replayedSeal == expectedSeal
            replayOk = true

    of walAdvanceEpoch:
      if pos == bodyEnd:
        memStore.advanceEpoch()
        replayOk = true

    of walGcStage1:
      if pos == bodyEnd:
        discard memStore.sweepGcStage1Tombstone()
        replayOk = true

    of walGcStage2:
      if pos == bodyEnd:
        discard memStore.sweepGcStage2Reclaim()
        adjustSegCountersOnReclaim(segments, packObjectLocs, packBlobLocs, memStore)
        result.segments = segments
        var deadCells: seq[CanonicalC32]
        for c in canonicalCellSpans.keys:
          if c in memStore.objects and memStore.objects[c].lifecycle == olcReclaimed:
            deadCells.add(c)
        for c in deadCells: canonicalCellSpans.del(c)
        replayOk = true

    of walPostGitObject256:
      if pos + 2 <= bodyEnd:
        let gkByte = walBuf[pos]; inc pos
        let pflags = walBuf[pos]; inc pos
        var oid: Digest256
        var pSegId, uncompU32: uint32
        var pOff: uint64
        if gkByte <= uint8(ord(high(GitObjectKind))) and
           readBytesFixed[32](walBuf, pos, oid) and
           readU32BE(walBuf, pos, pSegId) and
           readU64BE(walBuf, pos, pOff) and
           readU32BE(walBuf, pos, uncompU32):
          let gk = GitObjectKind(gkByte)
          let reviveOnly = (pflags and 0x01'u8) != 0'u8
          if reviveOnly:
            if pos == bodyEnd and oid in memStore.gitObjects256 and
               memStore.gitObjects256[oid].lifecycle != olcReclaimed:
              discard memStore.reviveGitObjectClosure(oid)
              replayOk = true
          else:
            var walTreeEnts: seq[GitTreeEntry]
            var walCommitTree: Digest256
            var walCommitParents: seq[Digest256]
            var edgesParsedOk = true
            # Flag `0x02`: the record is compressed and/or delta framed.
            var recMeta = PackRecordMeta(
              segId: pSegId, offset: pOff, recBytes: PackMinRecordBytes + int(uncompU32),
              rpkKind: rpkKindFor(gk, isSha1Key(oid)), uncompressedLen: int(uncompU32))
            var recDepth = 0
            if (pflags and 0x02'u8) != 0'u8:
              var recBytesU32: uint32
              if pos + 6 + 32 > bodyEnd:
                edgesParsedOk = false
              else:
                recMeta.rpkKind = walBuf[pos]; inc pos
                discard readU32BE(walBuf, pos, recBytesU32)
                recMeta.recBytes = int(recBytesU32)
                recDepth = int(walBuf[pos]); inc pos
                discard readBytesFixed[32](walBuf, pos, recMeta.baseOid)
                if recMeta.rpkKind notin PackKinds or
                   fullKindOf(recMeta.rpkKind) != rpkKindFor(gk, isSha1Key(oid)):
                  edgesParsedOk = false
            if edgesParsedOk and pos < bodyEnd:
              case gk
              of gokBlob:
                edgesParsedOk = false
              of gokTree:
                var teCnt: uint32
                if (not readU32BE(walBuf, pos, teCnt)) or
                   (not hasRemainingRecords(uint64(teCnt), 36, pos, bodyEnd)):
                  edgesParsedOk = false
                else:
                  walTreeEnts = newSeq[GitTreeEntry](int(teCnt))
                  for k in 0 ..< int(teCnt):
                    if (not readString16(walBuf, pos, walTreeEnts[k].mode)) or
                       (not readString16(walBuf, pos, walTreeEnts[k].name)) or
                       (not readBytesFixed[32](walBuf, pos, walTreeEnts[k].childOid)):
                      edgesParsedOk = false
                      break
              of gokCommit:
                var pCnt: uint32
                if (not readBytesFixed[32](walBuf, pos, walCommitTree)) or
                   (not readU32BE(walBuf, pos, pCnt)) or
                   (not hasRemainingRecords(uint64(pCnt), 32, pos, bodyEnd)):
                  edgesParsedOk = false
                else:
                  walCommitParents = newSeq[Digest256](int(pCnt))
                  for k in 0 ..< int(pCnt):
                    if not readBytesFixed[32](walBuf, pos, walCommitParents[k]):
                      edgesParsedOk = false
                      break

            if edgesParsedOk and pos == bodyEnd:
              let loc = (pSegId, pOff)
              let segUnlinkedLater = (pSegId in futureUnlinkedSegs) and (pSegId notin openSegFds)
              let segBoundOk =
                (pSegId < reqActiveSegId) or (pSegId == reqActiveSegId and pOff < reqPackEnd)
              if segBoundOk:
                var bodyBytes: seq[byte]
                var haveBody = false
                let haveRecord = loc in packByLoc and packByLoc[loc].gitBlobOid == oid
                if oid in resolvedPackBytes and (haveRecord or segUnlinkedLater):
                  bodyBytes = resolvedPackBytes[oid]
                  haveBody = true

                if haveBody:
                  var tEnts: seq[GitTreeEntry]
                  var cTree: Digest256
                  var cParents: seq[Digest256]
                  var verr: string
                  if memStore.validateGitObjectClosureP2(gk, bodyBytes, tEnts, cTree, cParents, verr,
                                                         sha1 = isSha1Key(oid)):
                    discard memStore.registerDirectGitObject256(
                      gk, oid, bodyBytes, tEnts, cTree, cParents,
                      hasDiskLoc = true, diskSegId = pSegId, diskRecOffset = pOff
                    )
                    attachPackRecord(segments, packObjectLocs, packBlobLocs, oid, recMeta)
                    result.segments = segments
                    if gk == gokBlob:
                      memStore.packBlobs[oid].chainDepth = recDepth
                    replayOk = true
                elif segUnlinkedLater or haveRecord:
                  var verr: string
                  if memStore.validateParsedGitGraphClosureP2(
                       gk, walTreeEnts, walCommitTree, walCommitParents, verr):
                    memStore.registerGhostHistoricalGitPostForUnlinkedSeg(
                      gk, oid, int(uncompU32), walTreeEnts, walCommitTree, walCommitParents
                    )
                    attachPackRecord(segments, packObjectLocs, packBlobLocs, oid, recMeta)
                    result.segments = segments
                    if gk == gokBlob:
                      memStore.packBlobs[oid].chainDepth = recDepth
                    replayOk = true

    of walPublishTreeRecipes:
      # A checkpoint is one tagged WAL frame, with no slab prerequisites for interiors.
      # Parse and hash-check the entire frame before changing even the in-memory graph.
      var root: Digest256
      var cnt: uint32
      var valid = readBytesFixed[32](walBuf, pos, root) and readU32BE(walBuf, pos, cnt)
      if valid and hasRemainingRecords(uint64(cnt), 72, pos, bodyEnd):
        var seen = initHashSet[Digest256]()
        for _ in 0'u32 ..< cnt:
          var oid, baseOid: Digest256
          var entries: seq[GitTreeEntry]
          # Registered one by one: a later recipe of this frame may name an earlier one.
          # A refusal below abandons the whole open.
          if not readTreeRecipe(walBuf, pos, bodyEnd, memStore.gitObjects256, oid, baseOid,
                                entries) or
             isSha1Key(oid) != isSha1Key(root) or oid in seen:
            valid = false
            break
          # Children must be earlier recipes or retained graph objects, in this namespace.
          for ent in entries:
            let child = memStore.gitObjects256.getOrDefault(ent.childOid)
            let retained = ent.childOid in memStore.gitObjects256 and child.lifecycle != olcReclaimed
            let kind = if ent.mode == "40000": gokTree
                       elif ent.mode == "160000": gokCommit else: gokBlob
            if isSha1Key(ent.childOid) != isSha1Key(root) or
               (ent.mode != "160000" and not retained) or (retained and child.kind != kind):
              valid = false
          if not valid or not memStore.registerTreeRecipe(oid, entries):
            valid = false
            break
          if memStore.gitObjects256[oid].isTreeRecipe:
            memStore.gitObjects256[oid].recipeBase = baseOid
            if oid in packObjectLocs:
              memStore.setPackBlobDiskLoc(oid, packObjectLocs[oid].segId, packObjectLocs[oid].offset)
          seen.incl(oid)
        if valid and pos == bodyEnd and
           (root in seen or (root in memStore.gitObjects256 and
             memStore.gitObjects256[root].kind == gokTree and
             memStore.gitObjects256[root].lifecycle != olcReclaimed)):
          discard memStore.reviveGitObjectClosure(root)
          replayOk = true

    of walSetCommitHorizon:
      var depthI32: int32
      if readI32BE(walBuf, pos, depthI32) and depthI32 >= 0 and pos == bodyEnd:
        memStore.setCommitHorizon(int(depthI32))
        replayOk = true

    of walPinGitRef256:
      var refName: string
      var targetOid: Digest256
      if readString16(walBuf, pos, refName) and
         readBytesFixed[32](walBuf, pos, targetOid) and pos == bodyEnd:
        if targetOid in memStore.gitObjects256 and
           memStore.gitObjects256[targetOid].lifecycle != olcReclaimed:
          discard memStore.reviveGitObjectClosure(targetOid, memStore.refParentBudget(refName))
          memStore.gitRefs256[refName] = targetOid
          replayOk = true

    of walUnpinGitRef256:
      var refName: string
      if readString16(walBuf, pos, refName) and pos == bodyEnd:
        memStore.gitRefs256.del(refName)
        replayOk = true

    of walTouchGitObjects:
      var touchEpochI32: int32
      var cntU32: uint32
      if readI32BE(walBuf, pos, touchEpochI32) and readU32BE(walBuf, pos, cntU32):
        if pos + int(cntU32) * 32 == bodyEnd:
          for _ in 0'u32 ..< cntU32:
            var toid: Digest256
            discard readBytesFixed[32](walBuf, pos, toid)
            if toid in memStore.gitObjects256 and
               memStore.gitObjects256[toid].lifecycle != olcReclaimed:
              var grec = memStore.gitObjects256[toid]
              grec.lastTouchedEpoch = max(grec.lastTouchedEpoch, int(touchEpochI32))
              memStore.gitObjects256[toid] = grec
            if toid in memStore.packBlobs and
               memStore.packBlobs[toid].lifecycle != olcReclaimed:
              var brec = memStore.packBlobs[toid]
              brec.lastTouchedEpoch = max(brec.lastTouchedEpoch, int(touchEpochI32))
              memStore.packBlobs[toid] = brec
          replayOk = true

    of walCreateWorkspace:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var wid: string
      if readString16(bodySlice, pos, wid) and pos + 1 == bodyEnd:
        let sha1Byte = bodySlice[pos]; inc pos
        if sha1Byte <= 1'u8:
          let cr = memStore.createWorkspace(wid, sha1Byte == 1'u8)
          if cr.status == wosOk:
            replayOk = true

    of walWorkspacePutLeaf:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var wid, lpath, lmode: string
      var loid: Digest256
      if readString16(bodySlice, pos, wid) and
         readString16(bodySlice, pos, lpath) and
         readString16(bodySlice, pos, lmode) and
         readBytesFixed[32](bodySlice, pos, loid) and pos == bodyEnd:
        let pr = memStore.putWorkspaceLeaf(wid, lpath, lmode, loid)
        if pr.status == wosOk:
          replayOk = true

    of walWorkspaceDeleteLeaf:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var wid, lpath: string
      if readString16(bodySlice, pos, wid) and
         readString16(bodySlice, pos, lpath) and pos == bodyEnd:
        let dr = memStore.deleteWorkspaceLeaf(wid, lpath)
        if dr.status == wosOk:
          replayOk = true

    of walWorkspaceMount:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var parentId, mprefix, childId: string
      var expectedChildStepId: Digest256
      if readString16(bodySlice, pos, parentId) and
         readString16(bodySlice, pos, mprefix) and
         readString16(bodySlice, pos, childId) and
         readBytesFixed[32](bodySlice, pos, expectedChildStepId) and pos == bodyEnd:
        if childId in memStore.workspaces and
           memStore.workspaces[childId].state.stepId() == expectedChildStepId:
          let mr = memStore.mountWorkspaceSubhandle(parentId, mprefix, childId)
          if mr.status == wosOk and mr.childStepId == expectedChildStepId:
            replayOk = true

    of walWorkspaceUnmount:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var parentId, mprefix: string
      if readString16(bodySlice, pos, parentId) and
         readString16(bodySlice, pos, mprefix) and pos == bodyEnd:
        let ur = memStore.unmountWorkspaceSubhandle(parentId, mprefix)
        if ur.status == wosOk:
          replayOk = true

    of walWorkspaceMoveMount:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var parentId, oldPref, newPref: string
      if readString16(bodySlice, pos, parentId) and
         readString16(bodySlice, pos, oldPref) and
         readString16(bodySlice, pos, newPref) and pos == bodyEnd:
        let mvr = memStore.moveWorkspaceMount(parentId, oldPref, newPref)
        if mvr.status == wosOk:
          replayOk = true

    of walWorkspaceBatchApply:
      template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
      var dstId, cloneSrcId: string
      var expectedFinalStep: Digest256
      var delMntCnt, delLeafCnt, putLeafCnt, putMntCnt: uint32
      if readString16(bodySlice, pos, dstId) and pos < bodyEnd:
        let sha1Byte = bodySlice[pos]; inc pos
        if sha1Byte <= 1'u8 and
           readString16(bodySlice, pos, cloneSrcId) and
           readBytesFixed[32](bodySlice, pos, expectedFinalStep) and
           readU32BE(bodySlice, pos, delMntCnt) and
           hasRemainingRecords(uint64(delMntCnt), 3, pos, bodyEnd):
          var delta = WorkspaceBatchDelta(
            cloneFromWorkspaceId: cloneSrcId,
            expectedFinalStepId: expectedFinalStep
          )
          var parseOk = true
          for _ in 0'u32 ..< delMntCnt:
            var mp: string
            if not readString16(bodySlice, pos, mp): parseOk = false; break
            delta.delMounts.add(mp)
          if parseOk and readU32BE(bodySlice, pos, delLeafCnt) and
             hasRemainingRecords(uint64(delLeafCnt), 3, pos, bodyEnd):
            for _ in 0'u32 ..< delLeafCnt:
              var lp: string
              if not readString16(bodySlice, pos, lp): parseOk = false; break
              delta.delLeaves.add(lp)
          else:
            parseOk = false
          if parseOk and readU32BE(bodySlice, pos, putLeafCnt) and
             hasRemainingRecords(uint64(putLeafCnt), 43, pos, bodyEnd):
            for _ in 0'u32 ..< putLeafCnt:
              var lp, lm: string
              var loid: Digest256
              if not readString16(bodySlice, pos, lp) or
                 not readString16(bodySlice, pos, lm) or
                 not readBytesFixed[32](bodySlice, pos, loid):
                parseOk = false; break
              delta.putLeaves.add((path: lp, mode: lm, oid: loid))
          else:
            parseOk = false
          if parseOk and readU32BE(bodySlice, pos, putMntCnt) and
             hasRemainingRecords(uint64(putMntCnt), 37, pos, bodyEnd):
            for _ in 0'u32 ..< putMntCnt:
              var mp, chint: string
              var csid: Digest256
              if not readString16(bodySlice, pos, mp) or
                 not readBytesFixed[32](bodySlice, pos, csid) or
                 not readString16(bodySlice, pos, chint):
                parseOk = false; break
              delta.putMounts.add((prefix: mp, childStepId: csid, childHintId: chint))
          else:
            parseOk = false

          if parseOk and pos == bodyEnd:
            var bErr: string
            if memStore.applyWorkspaceBatchDelta(dstId, sha1Byte == 1'u8, delta, bErr) == wosOk:
              replayOk = true

    if not replayOk:
      if op in [walPublishTreeRecipes, walCreateWorkspace, walWorkspacePutLeaf,
                walWorkspaceDeleteLeaf, walWorkspaceMount, walWorkspaceUnmount,
                walWorkspaceMoveMount, walWorkspaceBatchApply]:
        # A complete authenticated recipe/workspace frame is never an EOF tear. Inconsistent graph,
        # canonical encoding, closure failure, or tampered LtHash1024 step commitment is corruption!
        raiseDiskCorruption("Invalid committed " & $op & " frame at WAL offset " &
                            $(startWalOffset + uint64(wOff)))
      break

    if op != walRollPackSegment:
      committedActivePackOffset = reqPackEnd
      if committedActiveSegId in segments:
        var act = segments[committedActiveSegId]
        act.committedBytes = reqPackEnd
        act.queuedEndOffset = reqPackEnd
        segments[committedActiveSegId] = act
    committedCellsCount = reqCellsEnd
    inc report.walRecordsReplayed
    wOff += recTotal

  if wOff < walBuf.len and ((not stoppedOnSlabShortage) or stoppedOnCorruptOnDiskSlab):
    let lookFrom =
      if stoppedFrameWasTagValid: wOff + stoppedFrameRecTotal
      else: wOff + 1
    if hasValidWalFrameAfter(walBuf, lookFrom):
      raiseDiskCorruption(
        "Mid-file corruption during WAL replay: valid RWL1 frame follows failed/corrupt frame at offset " &
        $(int64(startWalOffset) + int64(wOff))
      )

  if origWalBytes > 0'i64 and activeWalScan.maxCommittedSegId > committedActiveSegId:
    raiseDiskCorruption(
      "Mid-store slab loss before WAL-committed segment rollover (committed seg " &
      $activeWalScan.maxCommittedSegId & " > replayed seg " & $committedActiveSegId & ")"
    )

  # Count intact WAL frames past `wOff` rolled back due to missing/corrupted slab dependencies
  var scanOff = wOff
  while scanOff + WalMinRecordBytes <= walBuf.len:
    if walBuf[scanOff + 0] != byte(ord('R')) or walBuf[scanOff + 1] != byte(ord('W')) or
       walBuf[scanOff + 2] != byte(ord('L')) or walBuf[scanOff + 3] != byte(ord('1')):
      break
    var shPos = scanOff + 4
    var sbLenU32: uint32
    if not readU32BE(walBuf, shPos, sbLenU32): break
    if int(sbLenU32) < WalCommonBodyHeaderBytes or int64(sbLenU32) > MaxSlabPayloadBytes: break
    let sbLen = int(sbLenU32)
    let sTotal = WalHeaderBytes + sbLen + RecordTagBytes
    if scanOff + sTotal > walBuf.len: break
    let sExpTag = computeTag16(walBuf.toOpenArray(scanOff, scanOff + WalHeaderBytes + sbLen - 1))
    var sGotTag: array[16, byte]
    var sTagPos = scanOff + WalHeaderBytes + sbLen
    if not readBytesFixed[16](walBuf, sTagPos, sGotTag) or sGotTag != sExpTag: break
    inc report.walFramesRolledBack
    scanOff += sTotal

  let targetCellsBytes = int64(committedCellsCount) * int64(CellBytes)

  # Audit before Phase 4, so a failed open never repairs or unlinks anything first.
  for oid, meta in packObjectLocs:
    if (meta.rpkKind and PackFlagDelta) != 0'u8 and
       (oid in memStore.gitObjects256 and memStore.gitObjects256[oid].lifecycle != olcReclaimed):
      let depth = physicalDeltaDepth(packObjectLocs, oid)
      checkNoDiskCorruption(depth >= 1 and depth <= MaxGitDeltaChainDepth,
                            "Unbounded or missing physical delta chain")
      checkNoDiskCorruption(meta.baseOid in packObjectLocs and
        fullKindOf(packObjectLocs[meta.baseOid].rpkKind) == fullKindOf(meta.rpkKind) and
        isSha1Key(meta.baseOid) == isSha1Key(oid), "Incompatible physical delta base")

  # Physical record ownership is authoritative after snapshot restore and WAL replay.
  # A cell-backed blob can acquire/reuse a slab record later; do not leave its Git index
  # alias pointing at an earlier, evacuated location (or with no location after promotion).
  for oid, meta in packObjectLocs:
    memStore.setPackBlobDiskLoc(oid, meta.segId, meta.offset)

  # Audit the replayed logical/physical graph BEFORE any repair or unlink. Otherwise a
  # stale handle/Git alias could be reported only after open had already mutated the files.
  let cleanSnapshot = usedSnapshot and report.walRecordsReplayed == 0 and wOff == walBuf.len
  if not cleanSnapshot:
    result.store = memStore
    result.segments = segments
    result.packBlobLocs = packBlobLocs
    result.cellsEndCount = committedCellsCount
    result.lastRecovery = report
    try:
      result.verifyDiskStoreClosure()
    except IOError as e:
      raiseDiskCorruption("Invalid recovered store closure: " & e.msg)

  # --- Phase 4: Deferred Empty-Store Creations, Truncate Torn Tails & Complete Unlinks (`wal` -> `cells` -> `segments`) ---
  var dirMutated = false
  for tmpPath in staleTmpPaths:
    if unlinkIdempotent(tmpPath):
      dirMutated = true
  if unlinkInvalidSnapInPhase4:
    if unlinkIdempotent(snapPath):
      dirMutated = true

  if cellsFd < 0:
    cellsFd = posix.open(cellsPath.cstring, createFlags, 0o644)
    if cellsFd < 0:
      raiseOSError(osLastError(), "Failed to create " & cellsPath)
    result.cellsFd = cellsFd
    dirMutated = true
  if wal.fds.len == 0:
    let path = walSegmentPath(dir, 1'u32)
    let wfd = posix.open(path.cstring, createFlags, 0o644)
    if wfd < 0:
      raiseOSError(osLastError(), "Failed to create " & path)
    wal.fds[1'u32] = wfd
    wal.sizes[1'u32] = 0'i64
    walChunks = @[WalChunk(segId: 1'u32)]
    dirMutated = true
  if (not usedSnapshot) and diskSegSizes.len == 0 and origWalBytes == 0'i64 and origCellsBytes == 0'i64 and
     (1'u32 notin openSegFds):
    let seg1Path = packSegmentPath(dir, 1'u32)
    let fd1 = posix.open(seg1Path.cstring, createFlags, 0o644)
    if fd1 < 0:
      raiseOSError(osLastError(), "Failed to create " & seg1Path)
    openSegFds[1'u32] = fd1
    diskSegSizes[1'u32] = 0'i64
    existingSegIds.add(1'u32)
    if 1'u32 in segments:
      var s1 = segments[1'u32]
      s1.fd = fd1
      segments[1'u32] = s1
    dirMutated = true

  # The segment holding the last replayed frame stays active; anything after it is rolled back
  # (newest first, so that a second power cut leaves a gapless prefix).
  var last = 0
  for k in 1 ..< walChunks.len:
    if walChunks[k].bufStart < wOff: last = k
  for k in countdown(walChunks.high, last + 1):
    if unlinkIdempotent(walSegmentPath(dir, walChunks[k].segId)):
      dirMutated = true
      if walChunks[k].size > 0:
        report.walBytesTruncated += walChunks[k].size
        report.hadTruncation = true
  if last < walChunks.high:
    fsyncDirectory(dir)
  let activeWalId = walChunks[last].segId
  let activeWalBytes = walChunks[last].fileStart + int64(wOff - walChunks[last].bufStart)
  if activeWalBytes != walChunks[last].size:
    ftruncateChecked(wal.fds[activeWalId], activeWalBytes)
    fsyncChecked(wal.fds[activeWalId])
    report.walBytesTruncated += walChunks[last].size - activeWalBytes
    report.hadTruncation = true
  # Finish a reclamation that a power cut interrupted after `index.snap` was committed.
  for id in wal.sizes.keys:
    if id < walChunks[0].segId and unlinkIdempotent(walSegmentPath(dir, id)):
      dirMutated = true

  if origCellsBytes != targetCellsBytes:
    ftruncateChecked(cellsFd, targetCellsBytes)
    fsyncChecked(cellsFd)
    report.cellsBytesTruncated = origCellsBytes - targetCellsBytes
    report.hadTruncation = true

  for sid in existingSegIds:
    let sfd = openSegFds[sid]
    let origSegLen = diskSegSizes[sid]
    if sid > committedActiveSegId:
      # Uncommitted orphan future segment from a mid-rollover power cut before WAL fsync!
      discard posix.close(sfd)
      openSegFds.del(sid)
      if unlinkIdempotent(packSegmentPath(dir, sid)):
        dirMutated = true
        inc report.orphanSegmentsUnlinked
        report.packBytesTruncated += origSegLen
        report.hadTruncation = true
      if sid in segments:
        segments.del(sid)
    elif sid in segments and segments[sid].unlinked:
      # WAL committed unlink/evacuation before power cut -> complete `posix.unlink` idempotently!
      discard posix.close(sfd)
      openSegFds.del(sid)
      var seg = segments[sid]
      seg.fd = -1
      segments[sid] = seg
      if unlinkIdempotent(packSegmentPath(dir, sid)):
        dirMutated = true
        inc report.pendingUnlinksCompleted
    else:
      let targetSegBytes =
        if sid == committedActiveSegId: int64(committedActivePackOffset)
        elif sid in segments: int64(segments[sid].committedBytes)
        else: 0'i64
      if origSegLen != targetSegBytes:
        ftruncateChecked(sfd, targetSegBytes)
        fsyncChecked(sfd)
        report.packBytesTruncated += (origSegLen - targetSegBytes)
        report.hadTruncation = true
      discard seekEndChecked(sfd)
      if sid in segments:
        var seg = segments[sid]
        seg.fd = sfd
        seg.committedBytes = uint64(targetSegBytes)
        seg.queuedEndOffset = uint64(targetSegBytes)
        segments[sid] = seg

  if dirMutated:
    fsyncDirectory(dir)

  discard seekEndChecked(cellsFd)
  discard seekEndChecked(wal.fds[activeWalId])

  checkDiskInvariant(committedActiveSegId in segments, "Missing active pack segment entry")
  let activeFd = segments[committedActiveSegId].fd
  checkDiskInvariant(activeFd >= 0, "Active pack segment must have an open file descriptor")

  result.activeSegId = committedActiveSegId
  result.packPath = packSegmentPath(dir, committedActiveSegId)
  result.packFd = activeFd
  result.segments = move(segments)
  result.store = memStore
  result.packEndOffset = committedActivePackOffset
  result.cellsEndCount = committedCellsCount
  result.walSegId = activeWalId
  result.walFirstSegId = walChunks[0].segId
  result.walSegBytes = uint64(activeWalBytes)
  result.walEndOffset = uint64(activeWalBytes)
  result.walPath = walSegmentPath(dir, activeWalId)
  result.walHistoryPruned = walChunks[0].segId > 1'u32 or
    (walChunks[0].segId == 1'u32 and startsWithSegmentHeader(wal, 1'u32))
  result.packBlobLocs = move(packBlobLocs)
  result.canonicalCellSpans = move(canonicalCellSpans)
  result.coordPathMap = move(coordPathMap)
  result.lastRecovery = report
  result.attachLazyLoaders()

  if cleanSnapshot: ## otherwise the full closure was audited before Phase 4
    result.verifyCleanSnapshotFastClosure()
  result.walFd = wal.fds[activeWalId]
  for id, wfd in wal.fds:
    if id != activeWalId: discard posix.close(wfd)
  result.lockFd = lock.fd
  result.lockOwnerPid = getCurrentProcessId()
  openSucceeded = true

proc close*(ds: RoCaosDiskStore, writeSnapshot: bool = false) =
  if ds != nil and ds.isOpen:
    try:
      if writeSnapshot:
        ds.writeIndexSnapshot()
      else:
        ds.flushDirtyTouchesToWal()
        ds.syncOrdered()
    finally:
      for sid, seg in ds.segments.mpairs:
        if seg.fd >= 0:
          discard posix.close(seg.fd)
          seg.fd = -1
      if ds.walFd >= 0:
        discard posix.close(ds.walFd)
        ds.walFd = -1
      if ds.cellsFd >= 0:
        discard posix.close(ds.cellsFd)
        ds.cellsFd = -1
      if ds.lockFd >= 0:
        # A forked child shares the lock: only its owner may drop it early.
        if ds.lockOwnerPid == getCurrentProcessId():
          discard c_flock(ds.lockFd, LOCK_UN)
        discard posix.close(ds.lockFd)
        ds.lockFd = -1
      ds.clearDeltaBaseCache()
      # The loaders capture `ds`: drop the cycle so ARC builds free the store.
      ds.store.packPayloadLoader = nil
      ds.store.cellSpanLoader = nil
      ds.packFd = -1
      ds.isOpen = false

# ---------------------------------------------------------------------------
# 8. Rolling Slab Segments, Append-Only Transactions & Sparse Evacuation
# ---------------------------------------------------------------------------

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

proc rollPackSegment*(ds: RoCaosDiskStore, emitWalFrame: bool = true): uint32 {.discardable.} =
  ## Seals & `fsync`s the current active `pack_delta.<seg>.slab`, opens
  ## `pack_delta.<activeSegId + 1:06d>.slab`, `fsync`s the parent directory, and records
  ## `walRollPackSegment` so sealed `(segId, offset)` coordinates never move (`P10`).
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
  attachPackRecord(ds.segments, ds.packObjectLocs, ds.packBlobLocs, oid256, PackRecordMeta(
    segId: segId,
    offset: off,
    recBytes: rec.len,
    rpkKind: kind,
    uncompressedLen: uncompressedLen,
    baseOid: (if isDeltaKind(kind): baseBlobOid else: default(Digest256))
  ))
  ds.store.setPackBlobDiskLoc(oid256, segId, off)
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

proc registerHandle*(ds: RoCaosDiskStore, handleId: string,
                     pinnedReducer: MergeReducerKind,
                     ownerAcl: uint32): RoCaosHandle =
  doAssert ds.isOpen
  result = ds.store.registerHandle(handleId, pinnedReducer, ownerAcl)
  var body: seq[byte]
  body.add(uint8(ord(pinnedReducer)))
  body.putU32BE(ownerAcl)
  body.putString16(handleId)
  ds.queueWalFrame(walRegisterHandle, body)
  ds.maybeAutoSync()

proc bindArgCoordsPath*(ds: RoCaosDiskStore, handleId: string,
                        coords: ArgTreeCoords5, path: string) =
  ds.coordPathMap[(handleId, coords)] = path

proc resolvePathForCommit*(ds: RoCaosDiskStore, handleId: string,
                           coords: ArgTreeCoords5): string =
  let key = (handleId, coords)
  if key in ds.coordPathMap:
    return ds.coordPathMap[key]
  defaultPathForCoords(coords)

proc applyCommitToHandle*(ds: RoCaosDiskStore, handleId: string,
                          commit: UnpackedCommit, path: string = "/",
                          hlcTick: uint64 = 0'u64,
                          claimedReducer: MergeReducerKind = mrAppendLog,
                          checkClaimedReducer: bool = false,
                          expectedParentC: CanonicalC32 = default(CanonicalC32),
                          hasExpectedParent: bool = false,
                          ingressSrcIpv6: OverlayIPv6 = default(OverlayIPv6),
                          sealIngressIpv6: bool = false): ApplyResult =
  doAssert ds.isOpen
  # Nim passes large values by reference: a caller may hand in `handle.headCommitC` itself, which
  # this write changes before the WAL record is framed. Log what the caller asked for.
  var expectedParent = expectedParentC
  var path = path
  let slabsBefore = ds.store.stats.cellsAppendedToSlabs
  result = ds.store.applyCommitToHandle(
    handleId = handleId,
    commit = commit,
    path = path,
    hlcTick = hlcTick,
    claimedReducer = claimedReducer,
    checkClaimedReducer = checkClaimedReducer,
    expectedParentC = expectedParent,
    hasExpectedParent = hasExpectedParent,
    ingressSrcIpv6 = ingressSrcIpv6,
    sealIngressIpv6 = sealIngressIpv6
  )
  if (not result.ok) and (not result.conflictEmitted):
    return
  if result.ok and result.wireCells.len == 0:
    return

  var cellStartIdx: uint64
  var cellCount: uint16
  var hasRotHead = false
  var hasUvMeta = false
  var uvTargetOid, uvPayloadDig: Digest256
  var uvUncompLen = 0'u32

  if result.conflictEmitted:
    cellStartIdx = ds.queueCells(commit.rawCells)
    cellCount = uint16(commit.rawCells.len)
    discard ds.queueCells([result.conflictCell])
  else:
    let c = canonicalC(result.appliedCell)
    if ds.store.stats.cellsAppendedToSlabs > slabsBefore or c notin ds.canonicalCellSpans:
      cellStartIdx = ds.queueCells(result.wireCells)
      cellCount = uint16(result.wireCells.len)
      ds.canonicalCellSpans[c] = (cellStartIdx, cellCount)
      ds.store.setCanonicalCellDiskSpan(c, cellStartIdx, cellCount)
    else:
      let span = ds.canonicalCellSpans[c]
      cellStartIdx = span.startIdx
      cellCount = span.count
      let storedHead = ds.preadCellAt(cellStartIdx)
      var expectedHead = storedHead
      if sealIngressIpv6 and inspectCell(storedHead).kind == ckHeadPointer:
        expectedHead = rehomeCellIpv6(storedHead, ingressSrcIpv6, inspectCell(storedHead).routeFlags)
      if expectedHead != result.appliedCell:
        hasRotHead = true

    let appliedInfo = inspectCell(result.appliedCell)
    ds.coordPathMap[(handleId, appliedInfo.argPath)] = path

    if commit.headInfo.verb == uvDeltaPut:
      let h = ds.store.handles[handleId]
      let entKey =
        if h.pinnedReducer == mrAppendLog: "log:" & $(h.nextLogSeq - 1'u64)
        else: path
      if entKey in h.entries and h.entries[entKey].hasGitBlob:
        hasUvMeta = true
        uvTargetOid = h.entries[entKey].gitBlobOid
        uvPayloadDig = h.entries[entKey].payloadDigest
        uvUncompLen = uint32(ds.store.packBlobs[uvTargetOid].uncompressedLen)

  var flags = 0'u8
  if sealIngressIpv6:       flags = flags or 0x01'u8
  if checkClaimedReducer:   flags = flags or 0x02'u8
  if hasExpectedParent:     flags = flags or 0x04'u8
  if hasRotHead:            flags = flags or 0x08'u8
  if result.conflictEmitted: flags = flags or 0x10'u8
  if hasUvMeta:             flags = flags or 0x20'u8

  var body: seq[byte]
  body.add(uint8(ord(wpskApplyCellCommit)))
  body.putString16(handleId)
  body.putString16(path)
  body.putU64BE(cellStartIdx)
  body.putU16BE(cellCount)
  body.putU64BE(hlcTick)
  body.add(flags)
  body.add(uint8(ord(claimedReducer)))
  if sealIngressIpv6:
    for b in ingressSrcIpv6: body.add(b)
  if hasExpectedParent:
    for b in expectedParent: body.add(b)
  if hasRotHead:
    body.putCell64(result.appliedCell)
  if hasUvMeta:
    body.putBytes32(uvTargetOid)
    body.putBytes32(uvPayloadDig)
    body.putU32BE(uvUncompLen)

  ds.queueWalFrame(walPutEntry, body)
  ds.maybeAutoSync()

proc putBulkOrGitDelta*(ds: RoCaosDiskStore, handleId: string,
                        path: string, fullPayload: seq[byte],
                        argCoords: ArgTreeCoords5,
                        dstIpv6: OverlayIPv6,
                        hlcTick: uint64 = 0'u64,
                        preferArgTreeInline: bool = true,
                        explicitBaseOid: Digest256 = default(Digest256),
                        hasExplicitBase: bool = false,
                        claimedReducer: MergeReducerKind = mrAppendLog,
                        checkClaimedReducer: bool = false,
                        expectedParentC: CanonicalC32 = default(CanonicalC32),
                        hasExpectedParent: bool = false): ApplyResult =
  doAssert ds.isOpen
  # As in `applyCommitToHandle`: these may alias handle state that the write below replaces.
  var expectedParent = expectedParentC
  var explicitBase = explicitBaseOid
  var coords = argCoords
  var path = path
  let slabsBefore = ds.store.stats.cellsAppendedToSlabs
  let packEntriesBefore = ds.store.stats.packSlabEntriesAppended

  result = ds.store.putBulkOrGitDeltaToHandle(
    handleId = handleId,
    path = path,
    fullPayload = fullPayload,
    argCoords = coords,
    dstIpv6 = dstIpv6,
    hlcTick = hlcTick,
    preferArgTreeInline = preferArgTreeInline,
    explicitBaseOid = explicitBase,
    hasExplicitBase = hasExplicitBase,
    claimedReducer = claimedReducer,
    checkClaimedReducer = checkClaimedReducer,
    expectedParentC = expectedParent,
    hasExpectedParent = hasExpectedParent
  )
  if (not result.ok) and (not result.conflictEmitted):
    return
  if result.ok and result.wireCells.len == 0:
    return

  let payloadDigest = sha256Digest(fullPayload)

  if result.conflictEmitted:
    let targetBlobOid = gitBlobDigestOnly(fullPayload)
    var loc: PackSlabLoc
    if targetBlobOid in ds.packObjectLocs:
      loc = (ds.packObjectLocs[targetBlobOid].segId, ds.packObjectLocs[targetBlobOid].offset)
    else:
      loc = ds.queuePackRecord(PackKindFullBase, fullPayload.len,
                               targetBlobOid, default(Digest256), fullPayload)
    let conflictIdx = ds.queueCells([result.conflictCell])
    var flags = 0x10'u8
    if preferArgTreeInline: flags = flags or 0x01'u8
    if hasExplicitBase:     flags = flags or 0x02'u8
    if checkClaimedReducer: flags = flags or 0x04'u8
    if hasExpectedParent:   flags = flags or 0x08'u8
    var body: seq[byte]
    body.add(uint8(ord(wpskBulkOrPackDelta)))
    body.putString16(handleId)
    body.putString16(path)
    body.putU32BE(loc.segId)
    body.putU64BE(loc.offset)
    body.putU64BE(conflictIdx)
    body.putBytes32(targetBlobOid)
    body.putBytes32(payloadDigest)
    body.putU32BE(uint32(fullPayload.len))
    body.putU32BE(0'u32)
    body.add(PackKindFullBase)
    body.putBytes32(default(Digest256))
    for b in coords: body.add(b)
    for b in dstIpv6: body.add(b)
    body.putU64BE(hlcTick)
    body.add(flags)
    body.add(uint8(ord(claimedReducer)))
    if hasExplicitBase:
      body.putBytes32(explicitBase)
    if hasExpectedParent:
      body.putBytes32(expectedParent)
    ds.queueWalFrame(walPutEntry, body)
    ds.maybeAutoSync()
    return

  let appliedInfo = inspectCell(result.appliedCell)
  let isExtRef = (appliedInfo.kind == ckHeadPointer and appliedInfo.theta[0] == ThetaHeadExternalRef)

  if not isExtRef:
    # Inline or single-packet commit (including `uvDeltaPut`!) -> stored directly in `cells.slab`!
    let c = canonicalC(result.appliedCell)
    var cellStartIdx: uint64
    var cellCount: uint16
    var hasRotHead = false
    if ds.store.stats.cellsAppendedToSlabs > slabsBefore or c notin ds.canonicalCellSpans:
      cellStartIdx = ds.queueCells(result.wireCells)
      cellCount = uint16(result.wireCells.len)
      ds.canonicalCellSpans[c] = (cellStartIdx, cellCount)
      ds.store.setCanonicalCellDiskSpan(c, cellStartIdx, cellCount)
    else:
      let span = ds.canonicalCellSpans[c]
      cellStartIdx = span.startIdx
      cellCount = span.count
      if ds.preadCellAt(cellStartIdx) != result.appliedCell:
        hasRotHead = true

    ds.coordPathMap[(handleId, appliedInfo.argPath)] = path

    let hasUvMeta = result.usedGitDelta
    let targetBlobOid = gitBlobDigestOnly(fullPayload)

    var flags = 0'u8
    if checkClaimedReducer: flags = flags or 0x02'u8
    if hasExpectedParent:   flags = flags or 0x04'u8
    if hasRotHead:          flags = flags or 0x08'u8
    if hasUvMeta:           flags = flags or 0x20'u8

    var body: seq[byte]
    body.add(uint8(ord(wpskApplyCellCommit)))
    body.putString16(handleId)
    body.putString16(path)
    body.putU64BE(cellStartIdx)
    body.putU16BE(cellCount)
    body.putU64BE(hlcTick)
    body.add(flags)
    body.add(uint8(ord(claimedReducer)))
    if hasExpectedParent:
      for b in expectedParent: body.add(b)
    if hasRotHead:
      body.putCell64(result.appliedCell)
    if hasUvMeta:
      body.putBytes32(targetBlobOid)
      body.putBytes32(payloadDigest)
      body.putU32BE(uint32(fullPayload.len))

    ds.queueWalFrame(walPutEntry, body)
    ds.maybeAutoSync()
    return

  # External `Mode 0 ExtRef` commit -> write `pack_delta.<seg>.slab` FIRST, `cells.slab` SECOND, `handles.wal` LAST!
  let targetBlobOid = gitBlobDigestOnly(fullPayload)
  doAssert ds.store.ensurePackBlobLoaded(targetBlobOid)
  let brec = ds.store.packBlobs[targetBlobOid]
  var loc: PackSlabLoc
  var rpkKind = PackKindFullBase
  var deltaLen = 0'u32
  var recBaseOid = default(Digest256)

  # A delta never replaces an existing record: others may delta against it (no physical cycles).
  if targetBlobOid notin ds.packObjectLocs or
     (ds.store.stats.packSlabEntriesAppended > packEntriesBefore and brec.kind != pskGitDelta):
    if brec.kind == pskFullBaseBlob or brec.baseBlobOid notin ds.packObjectLocs:
      # A delta blob whose base lives only in `cells.slab` has no record to delta against.
      rpkKind = PackKindFullBase
      loc = ds.queuePackRecord(PackKindFullBase, fullPayload.len,
                               targetBlobOid, default(Digest256), fullPayload)
    else:
      rpkKind = PackKindRefDelta
      deltaLen = uint32(brec.deltaBytes.len)
      recBaseOid = brec.baseBlobOid
      loc = ds.queuePackRecord(PackKindRefDelta, brec.uncompressedLen,
                               targetBlobOid, brec.baseBlobOid, brec.deltaBytes)
  else:
    let meta = ds.packObjectLocs[targetBlobOid]
    loc = (meta.segId, meta.offset)
    # An existing (possibly compressed `/object`) record is referenced, not rewritten.
    ds.store.setPackBlobDiskLoc(targetBlobOid, meta.segId, meta.offset)
    if meta.rpkKind == PackKindRefDelta:
      rpkKind = PackKindRefDelta
      recBaseOid = meta.baseOid
      deltaLen = uint32(meta.recBytes - PackMinRecordBytes)

  let c = canonicalC(result.appliedCell)
  var cellStartIdx: uint64
  if ds.store.stats.cellsAppendedToSlabs > slabsBefore or c notin ds.canonicalCellSpans:
    cellStartIdx = ds.queueCells([result.appliedCell])
    ds.canonicalCellSpans[c] = (cellStartIdx, 1'u16)
    ds.store.setCanonicalCellDiskSpan(c, cellStartIdx, 1'u16)
  else:
    cellStartIdx = ds.canonicalCellSpans[c].startIdx

  ds.coordPathMap[(handleId, coords)] = path

  var flags = 0'u8
  if preferArgTreeInline: flags = flags or 0x01'u8
  if hasExplicitBase:     flags = flags or 0x02'u8
  if checkClaimedReducer: flags = flags or 0x04'u8
  if hasExpectedParent:   flags = flags or 0x08'u8

  var body: seq[byte]
  body.add(uint8(ord(wpskBulkOrPackDelta)))
  body.putString16(handleId)
  body.putString16(path)
  body.putU32BE(loc.segId)
  body.putU64BE(loc.offset)
  body.putU64BE(cellStartIdx)
  body.putBytes32(targetBlobOid)
  body.putBytes32(payloadDigest)
  body.putU32BE(uint32(fullPayload.len))
  body.putU32BE(deltaLen)
  body.add(rpkKind)
  body.putBytes32(recBaseOid)
  for b in coords: body.add(b)
  for b in dstIpv6: body.add(b)
  body.putU64BE(hlcTick)
  body.add(flags)
  body.add(uint8(ord(claimedReducer)))
  if hasExplicitBase:
    body.putBytes32(explicitBase)
  if hasExpectedParent:
    body.putBytes32(expectedParent)

  ds.queueWalFrame(walPutEntry, body)
  ds.maybeAutoSync()

proc ingestPacket*(ds: RoCaosDiskStore, handleId: string, pkt: RoCaosPacket,
                   sealIngressIpv6: bool = true,
                   hlcBaseTick: uint64 = 0'u64): seq[ApplyResult] =
  doAssert ds.isOpen
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  inc ds.store.stats.packetsIngested
  ds.store.stats.wirePayloadBytesIngested += packetPayloadBytes(pkt)

  let scan = scanAndUnpackCells(pkt.cells)
  ds.store.stats.corruptedCellsIsolated += scan.corruptedCellIndices.len

  let savedSync = ds.syncEveryCommit
  ds.syncEveryCommit = false
  try:
    for idx, cm in scan.commits:
      let targetPath = ds.resolvePathForCommit(handleId, cm.headInfo.argPath)
      let tick =
        if hlcBaseTick > 0'u64: hlcBaseTick + uint64(idx)
        else: uint64(ds.store.stats.packetsIngested * 32 + idx)
      result.add(ds.applyCommitToHandle(
        handleId = handleId,
        commit = cm,
        path = targetPath,
        hlcTick = tick,
        ingressSrcIpv6 = pkt.srcIpv6,
        sealIngressIpv6 = sealIngressIpv6
      ))
  finally:
    ds.syncEveryCommit = savedSync

  if savedSync:
    ds.maybeAutoSync()

proc curryArgTreeHandles*(ds: RoCaosDiskStore, dstHandleId, baseHandleId, overlayHandleId: string,
                          mountPrefix: string, mountLevel: int, shiftOffset: int): RoCaosHandle =
  doAssert ds.isOpen
  doAssert mountLevel in 0 .. 4
  result = ds.store.curryArgTreeHandles(
    dstHandleId, baseHandleId, overlayHandleId, mountPrefix, mountLevel, shiftOffset
  )
  for p, ent in result.entries:
    ds.coordPathMap[(dstHandleId, ent.argCoords)] = p

  var body: seq[byte]
  body.add(uint8(ord(wpskCurryMount)))
  body.putString16(dstHandleId)
  body.putString16(baseHandleId)
  body.putString16(overlayHandleId)
  body.putString16(mountPrefix)
  body.putU16BE(uint16(mountLevel))
  body.putU32BE(cast[uint32](int32(shiftOffset)))
  ds.queueWalFrame(walPutEntry, body)
  ds.maybeAutoSync()

proc deleteHandleEntry*(ds: RoCaosDiskStore, handleId: string, path: string): bool =
  doAssert ds.isOpen
  # `handleId` / `path` may alias the entry that the delete frees.
  var handleId = handleId
  var path = path
  result = ds.store.deleteHandleEntry(handleId, path)
  if result:
    var body: seq[byte]
    body.putString16(handleId)
    body.putString16(path)
    ds.queueWalFrame(walDeleteEntry, body)
    ds.maybeAutoSync()

proc sealHandle*(ds: RoCaosDiskStore, handleId: string,
                 alignPageOnCheckpoint: bool = true): tuple[sealCell: RoCaosCell, netDiffCount: int] =
  doAssert ds.isOpen
  result = ds.store.sealHandle(handleId)
  let sealCellIdx = ds.queueCells([result.sealCell])
  if alignPageOnCheckpoint:
    ds.queuePageAlignCells()
  var body: seq[byte]
  body.putString16(handleId)
  body.putU64BE(sealCellIdx)
  ds.queueWalFrame(walSealHandle, body)
  ds.maybeAutoSync()

proc advanceEpoch*(ds: RoCaosDiskStore, alignPageOnEpoch: bool = true) =
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  if alignPageOnEpoch:
    ds.queuePageAlignCells()
  ds.store.advanceEpoch()
  let empty: array[0, byte] = []
  ds.queueWalFrame(walAdvanceEpoch, empty)
  ds.maybeAutoSync()

proc setCommitHorizon*(ds: RoCaosDiskStore, maxParentDepth: int) =
  ## `<= 0` is unlimited. Takes effect at the next GC; logged in the WAL and kept in `index.snap`.
  doAssert ds.isOpen
  let depth = clamp(maxParentDepth, 0, int(high(int32)))
  if depth == ds.store.commitHorizonDepth:
    return
  ds.flushDirtyTouchesToWal()
  ds.store.setCommitHorizon(depth)
  var body: seq[byte]
  body.putI32BE(int32(depth))
  ds.queueWalFrame(walSetCommitHorizon, body)
  ds.maybeAutoSync()

proc sweepGcStage1Tombstone*(ds: RoCaosDiskStore): int =
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  result = ds.store.sweepGcStage1Tombstone()
  let empty: array[0, byte] = []
  ds.queueWalFrame(walGcStage1, empty)
  ds.maybeAutoSync()

proc unlinkZeroLiveSealedSegment(ds: RoCaosDiskStore, segId: uint32): int64 =
  ## Commits `walUnlinkPackSegment(segId)` durably to `handles.wal` FIRST, then closes &
  ## physically `posix.unlink`s `pack_delta.<segId:06d>.slab` and `fsync`s `ds.dir` (`P10`).
  var seg = ds.segments[segId]
  doAssert seg.sealed and (not seg.unlinked) and segId < ds.activeSegId and
           seg.nonReclaimedRecordCount == 0
  let reclaimedBytes = int64(seg.committedBytes)
  var body: seq[byte]
  body.putU32BE(segId)
  ds.queueWalFrame(walUnlinkPackSegment, body)
  ds.syncOrdered()

  if seg.fd >= 0:
    discard posix.close(seg.fd)
  seg.fd = -1
  seg.unlinked = true
  ds.segments[segId] = seg

  discard unlinkIdempotent(packSegmentPath(ds.dir, segId))
  fsyncDirectory(ds.dir)
  inc ds.segmentsUnlinkedTotal
  reclaimedBytes

proc sweepGcStage2Reclaim*(ds: RoCaosDiskStore): int =
  doAssert ds.isOpen
  ds.flushDirtyTouchesToWal()
  result = ds.store.sweepGcStage2Reclaim()
  adjustSegCountersOnReclaim(ds.segments, ds.packObjectLocs, ds.packBlobLocs, ds.store)

  var deadCells: seq[CanonicalC32]
  for c in ds.canonicalCellSpans.keys:
    if c in ds.store.objects and ds.store.objects[c].lifecycle == olcReclaimed:
      deadCells.add(c)
  for c in deadCells: ds.canonicalCellSpans.del(c)

  let empty: array[0, byte] = []
  ds.queueWalFrame(walGcStage2, empty)

  # Zero-move physical `unlink` of any sealed segment whose non-reclaimed record count reached `0`!
  var zeroLiveSealed: seq[uint32]
  for sid, seg in ds.segments:
    if seg.sealed and (not seg.unlinked) and sid < ds.activeSegId and seg.nonReclaimedRecordCount == 0:
      zeroLiveSealed.add(sid)
  zeroLiveSealed.sort()

  if zeroLiveSealed.len > 0:
    for sid in zeroLiveSealed:
      discard ds.unlinkZeroLiveSealedSegment(sid)
  else:
    ds.maybeAutoSync()

proc compactSparseSegments*(ds: RoCaosDiskStore,
                            maxLiveRatio: float = 0.25): SegmentCompactionStats =
  ## Copy-forward compaction of sparse sealed segments (`live+tombstoned bytes / segment bytes <= maxLiveRatio`):
  ##   1. Copies surviving `RPK1` records verbatim into the active head segment and `posix.fsync`s
  ##      the destination segment(s) FIRST.
  ##   2. Writes & `posix.fsync`s `walEvacuatePackSegment(oldSegId, remappedLocs)` in `handles.wal`
  ##      SECOND (atomically switching in-memory `(segId, offset)` pointers).
  ##   3. Closes & `posix.unlink`s `pack_delta.<oldSegId:06d>.slab` + `fsyncDirectory(dir)` LAST.
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  ds.flushDirtyTouchesToWal()
  ds.syncOrdered()

  var candidateIds: seq[uint32]
  for sid, seg in ds.segments:
    if seg.sealed and (not seg.unlinked) and sid < ds.activeSegId:
      candidateIds.add(sid)
  candidateIds.sort()

  for oldSegId in candidateIds:
    let oldSeg = ds.segments[oldSegId]
    if oldSeg.unlinked or (not oldSeg.sealed) or oldSegId >= ds.activeSegId:
      continue
    inc result.segmentsEvaluated

    if oldSeg.nonReclaimedRecordCount == 0:
      result.bytesReclaimedOnDisk += ds.unlinkZeroLiveSealedSegment(oldSegId)
      inc result.segmentsCompacted
      continue

    let ratio = float(oldSeg.nonReclaimedRecordBytes) / float(max(1'u64, oldSeg.committedBytes))
    if ratio > maxLiveRatio:
      continue

    # Gather surviving (`olcLive` or `olcTombstoned`) records in ascending file-offset order
    type SurvivingRec = tuple[oid: Digest256, meta: PackRecordMeta]
    var surviving: seq[SurvivingRec]
    var totalEvacBytes = 0'u64
    for oid, meta in ds.packObjectLocs:
      if meta.segId == oldSegId:
        surviving.add((oid, meta))
        totalEvacBytes += uint64(meta.recBytes)
    surviving.sort(proc(a, b: SurvivingRec): int = cmp(a.meta.offset, b.meta.offset))

    if surviving.len == 0:
      var zseg = ds.segments[oldSegId]
      zseg.nonReclaimedRecordCount = 0
      zseg.nonReclaimedRecordBytes = 0'i64
      ds.segments[oldSegId] = zseg
      result.bytesReclaimedOnDisk += ds.unlinkZeroLiveSealedSegment(oldSegId)
      inc result.segmentsCompacted
      continue

    # If all evacuated records fit cleanly in a fresh segment but overflow the current active head,
    # roll the active head upfront so evacuation stays single-destination and zero-waste!
    var actSeg = ds.segments[ds.activeSegId]
    if actSeg.queuedEndOffset > 0'u64 and
       actSeg.queuedEndOffset + totalEvacBytes > uint64(ds.maxSegmentBytes) and
       totalEvacBytes <= uint64(ds.maxSegmentBytes):
      discard ds.rollPackSegment(emitWalFrame = true)
      ds.syncOrdered()

    type EvacPlaced = tuple[oid: Digest256, newSegId: uint32, newOffset: uint64, meta: PackRecordMeta]
    var placed = newSeqOfCap[EvacPlaced](surviving.len)
    var touchedDstSegs = initHashSet[uint32]()

    for item in surviving:
      var rkind: uint8
      var payBytes, fullRecBytes: seq[byte]
      let okRead = ds.preadVerifiedPackRecord(
        oldSegId, item.meta.offset, item.oid, rkind, payBytes, fullRecBytes
      )
      checkDiskInvariant(
        okRead and fullRecBytes.len == item.meta.recBytes,
        "Failed RPK1 checksum audit while evacuating sparse segment " & $oldSegId
      )

      var curDst = ds.segments[ds.activeSegId]
      if curDst.queuedEndOffset > 0'u64 and
         curDst.queuedEndOffset + uint64(fullRecBytes.len) > uint64(ds.maxSegmentBytes):
        discard ds.rollPackSegment(emitWalFrame = true)
        curDst = ds.segments[ds.activeSegId]

      let dstSegId = ds.activeSegId
      let dstOff = curDst.queuedEndOffset
      for b in fullRecBytes:
        curDst.pendingBytes.add(b)
      curDst.queuedEndOffset += uint64(fullRecBytes.len)
      ds.packEndOffset = curDst.queuedEndOffset
      ds.segments[dstSegId] = curDst
      touchedDstSegs.incl(dstSegId)

      placed.add((item.oid, dstSegId, dstOff, item.meta))
      result.bytesCopiedForward += int64(fullRecBytes.len)
      inc result.recordsEvacuated

    # STEP 1 (CRASH ORDER): Write & `posix.fsync` destination active segment(s) FIRST!
    var dstIds: seq[uint32]
    for dsid in touchedDstSegs: dstIds.add(dsid)
    dstIds.sort()
    for dsid in dstIds:
      var dseg = ds.segments[dsid]
      if dseg.pendingBytes.len > 0:
        writeAllFd(dseg.fd, dseg.pendingBytes)
        dseg.committedBytes += uint64(dseg.pendingBytes.len)
        dseg.pendingBytes.setLen(0)
        ds.segments[dsid] = dseg
        fsyncChecked(dseg.fd)
        inc ds.fsyncCountPack

    # STEP 2 (CRASH ORDER): Write & `posix.fsync` atomic `walEvacuatePackSegment` in `handles.wal` SECOND,
    # and switch in-memory `(segId, offset)` locations together with the WAL commit!
    var walBody = newSeqOfCap[byte](8 + placed.len * 85)
    walBody.putU32BE(oldSegId)
    walBody.putU32BE(uint32(placed.len))
    for p in placed:
      walBody.putBytes32(p.oid)
      walBody.putU32BE(p.newSegId)
      walBody.putU64BE(p.newOffset)
      walBody.putU32BE(uint32(p.meta.recBytes))
      walBody.add(p.meta.rpkKind)
      walBody.putU32BE(uint32(p.meta.uncompressedLen))
      walBody.putBytes32(p.meta.baseOid)
    ds.queueWalFrame(walEvacuatePackSegment, walBody)
    ds.syncOrdered()

    for p in placed:
      var newMeta = p.meta
      newMeta.segId = p.newSegId
      newMeta.offset = p.newOffset
      ds.packObjectLocs[p.oid] = newMeta
      ds.packBlobLocs[p.oid] = (p.newSegId, p.newOffset)
      ds.store.setPackBlobDiskLoc(p.oid, p.newSegId, p.newOffset)
      var dseg = ds.segments[p.newSegId]
      inc dseg.nonReclaimedRecordCount
      dseg.nonReclaimedRecordBytes += int64(p.meta.recBytes)
      ds.segments[p.newSegId] = dseg

    var oseg = ds.segments[oldSegId]
    let oldFileBytes = int64(oseg.committedBytes)
    if oseg.fd >= 0:
      discard posix.close(oseg.fd)
    oseg.fd = -1
    oseg.unlinked = true
    oseg.nonReclaimedRecordCount = 0
    oseg.nonReclaimedRecordBytes = 0'i64
    ds.segments[oldSegId] = oseg

    # STEP 3 (CRASH ORDER): Physically `posix.unlink` old sealed segment & `fsyncDirectory` LAST!
    discard unlinkIdempotent(packSegmentPath(ds.dir, oldSegId))
    fsyncDirectory(ds.dir)
    inc ds.segmentsUnlinkedTotal
    inc result.segmentsCompacted
    result.bytesReclaimedOnDisk += (oldFileBytes - int64(totalEvacBytes))

# ---------------------------------------------------------------------------
# 9. Direct `caosd` `/object` `256-Bit` Git Object & CAS Ref Operations
# ---------------------------------------------------------------------------

proc postGitObjectKeyed(ds: RoCaosDiskStore,
                        kind: GitObjectKind,
                        content: openArray[byte],
                        sha1: bool): tuple[
                          ok: bool, oid256: Digest256, hex64: string, err: string] =
  ## Validates CAOS `P2` referential closure (`tree` entries incl. `160000` gitlinks & `commit`
  ## `tree` + `parent` headers), revives any `olcTombstoned` children/parents (`P5`), and persists
  ## `blob`, `tree`, or `commit` durably in rolling `pack_delta.<seg>.slab` + `handles.wal`.
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if int64(content.len) > MaxSlabPayloadBytes:
    return (false, default(Digest256), "", "Git object payload exceeds MaxSlabPayloadBytes")
  var treeEntries: seq[GitTreeEntry]
  var commitTree: Digest256
  var commitParents: seq[Digest256]
  var verr: string
  let (oid256, _) = gitObjectKey(gitKindString(kind), content, sha1)
  let hex64 = oidHex(oid256)

  # A stored shallow boundary commit may be posted again although its parent is gone.
  let storedShallow = kind == gokCommit and ds.store.historyShallow and
    oid256 in ds.store.gitObjects256 and ds.store.gitObjects256[oid256].lifecycle != olcReclaimed
  if not storedShallow and
     not ds.store.validateGitObjectClosureP2(kind, content, treeEntries, commitTree, commitParents,
                                             verr, sha1 = sha1):
    return (false, default(Digest256), "", verr)

  # Check if already present and non-reclaimed (e.g., inline `<= 28 B` cell blob or tombstoned object!)
  if oid256 in ds.store.gitObjects256 and ds.store.gitObjects256[oid256].lifecycle != olcReclaimed:
    let wasTombstoned = (ds.store.gitObjects256[oid256].lifecycle == olcTombstoned)
    let revivedClosure = ds.store.reviveGitObjectClosure(oid256)
    let (_, touchAdv) = ds.store.probeGitObject256(oid256, countTouch = true)
    if touchAdv:
      ds.dirtyTouchedInEpoch.incl(oid256)
    if wasTombstoned or revivedClosure:
      var body: seq[byte]
      body.add(uint8(ord(kind)))
      body.add(0x01'u8) ## reviveOnly flag
      body.putBytes32(oid256)
      body.putU32BE(0'u32)
      body.putU64BE(0'u64)
      body.putU32BE(uint32(content.len))
      ds.queueWalFrame(walPostGitObject256, body)
      ds.maybeAutoSync()
    elif touchAdv:
      ds.maybeAutoSync()
    return (true, oid256, hex64, "")

  var bodyCopy = newSeq[byte](content.len)
  for i in 0 ..< content.len:
    bodyCopy[i] = content[i]

  var rpkKind = rpkKindFor(kind, sha1)
  var payload = bodyCopy
  var baseOid: Digest256
  var depth = 0
  let packed = zlibCompress(bodyCopy)
  if packed.len < payload.len:
    payload = packed
    rpkKind = rpkKind or PackFlagZlib

  # Delta against a recent similar object. An id that still has a record (a retained delta base)
  # is rewritten in full, so physical chains can never form a cycle.
  let cls = ord(kind) + (if sha1: 3 else: 0)
  var sketch: DeltaSketch
  if bodyCopy.len >= MinDeltaObjectBytes and bodyCopy.len <= MaxDeltaObjectBytes:
    sketch = deltaSketch(bodyCopy)
    let bucket = deltaSizeBucket(bodyCopy.len)
    if oid256 notin ds.packObjectLocs:
      var candidates: seq[DeltaCandidate]
      for b in max(0, bucket - 2) .. min(DeltaSizeBuckets - 1, bucket + 2):
        for cand in ds.deltaCandidates[cls][b]:
          if cand.len <= bodyCopy.len * 4 and bodyCopy.len <= cand.len * 4:
            candidates.add(cand)
      var best: array[2, tuple[score, idx: int]]
      for i, cand in candidates:
        # Skip expired candidates before ranking; otherwise a dead recent match can displace
        # live matches from both bounded encoder probes.
        if cand.oid notin ds.packObjectLocs or cand.oid notin ds.store.gitObjects256 or
           ds.store.gitObjects256[cand.oid].lifecycle != olcLive:
          continue
        let d = physicalDeltaDepth(ds.packObjectLocs, cand.oid)
        if d < 0 or d >= MaxGitDeltaChainDepth:
          continue
        let score = sketchOverlap(sketch, cand.sketch)
        if score > 0 and score >= best[0].score:
          best[1] = best[0]
          best[0] = (score, i)
        elif score > 0 and score >= best[1].score:
          best[1] = (score, i)
      for choice in best:
        if choice.score == 0:
          continue
        let candOid = candidates[choice.idx].oid
        if candOid notin ds.packObjectLocs or candOid notin ds.store.gitObjects256 or
           ds.store.gitObjects256[candOid].lifecycle != olcLive:
          continue
        var candDepth = physicalDeltaDepth(ds.packObjectLocs, candOid)
        if kind == gokBlob and candOid in ds.store.packBlobs:
          candDepth = if candDepth < 0: -1
                      else: max(candDepth, ds.store.packBlobs[candOid].chainDepth)
        if candDepth < 0 or candDepth >= MaxGitDeltaChainDepth:
          continue
        var baseBytes: seq[byte]
        let meta = ds.packObjectLocs[candOid]
        if kind == gokBlob:
          if not ds.store.resolveGitBlobBytes(candOid, baseBytes): continue
        elif ds.store.gitObjects256[candOid].contentLoaded:
          baseBytes = ds.store.gitObjects256[candOid].rawContent
        elif not ds.readPackContent(meta.segId, meta.offset, candOid, baseBytes):
          continue
        let delta = createGitDelta(baseBytes, bodyCopy)
        if delta.len >= bodyCopy.len:
          continue
        var framed = delta
        var framedKind = rpkKindFor(kind, sha1) or PackFlagDelta
        let packedDelta = zlibCompress(delta)
        if packedDelta.len < framed.len:
          framed = packedDelta
          framedKind = framedKind or PackFlagZlib
        if framed.len < payload.len:
          payload = framed
          rpkKind = framedKind
          baseOid = candOid
          depth = candDepth + 1
    ds.deltaCandidates[cls][bucket].add((oid256, bodyCopy.len, sketch))
    if ds.deltaCandidates[cls][bucket].len > DeltaCandidatesPerBucket:
      ds.deltaCandidates[cls][bucket].delete(0)

  let loc = ds.queuePackRecord(rpkKind, bodyCopy.len, oid256, baseOid, payload)
  discard ds.store.registerDirectGitObject256(
    kind = kind,
    oid256 = oid256,
    content = bodyCopy,
    treeEntries = treeEntries,
    commitTreeOid = commitTree,
    commitParents = commitParents,
    hasDiskLoc = true,
    diskSegId = loc.segId,
    diskRecOffset = loc.offset
  )

  if kind == gokBlob:
    ds.store.packBlobs[oid256].chainDepth = depth

  var walBody: seq[byte]
  walBody.add(uint8(ord(kind)))
  walBody.add(if isFramedKind(rpkKind): 0x02'u8 else: 0x00'u8)
  walBody.putBytes32(oid256)
  walBody.putU32BE(loc.segId)
  walBody.putU64BE(loc.offset)
  walBody.putU32BE(uint32(bodyCopy.len))
  if isFramedKind(rpkKind):
    walBody.add(rpkKind)
    walBody.putU32BE(uint32(PackMinRecordBytes + payload.len))
    walBody.add(uint8(depth))
    walBody.putBytes32(baseOid)
  case kind
  of gokBlob:
    discard
  of gokTree:
    walBody.putU32BE(uint32(treeEntries.len))
    for te in treeEntries:
      walBody.putString16(te.mode)
      walBody.putString16(te.name)
      walBody.putBytes32(te.childOid)
  of gokCommit:
    walBody.putBytes32(commitTree)
    walBody.putU32BE(uint32(commitParents.len))
    for p in commitParents:
      walBody.putBytes32(p)
  ds.queueWalFrame(walPostGitObject256, walBody)
  ds.maybeAutoSync()
  (true, oid256, hex64, "")

proc publishTreeCheckpoint*(ds: RoCaosDiskStore, leaves: openArray[GitTreeLeaf],
                            sha1: bool = false): tuple[ok: bool, root: Digest256, err: string] =
  ## Publish a tree-free step from leaf references. Hash-consed recipes are stored only in WAL
  ## and RIS1 v4; no interior `RPK1` record is written. Use CAS refs to retain chosen steps.
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let plan = planTreeRecipes(leaves, sha1)
  if not plan.ok: return (false, default(Digest256), plan.err)
  # Preflight every leaf before any writes/revivals. Directories are generated by the planner.
  for leaf in leaves:
    var err: string
    let ent = GitTreeEntry(mode: leaf.mode, name: "leaf", childOid: leaf.oid)
    if not ds.store.validateParsedGitGraphClosureP2(gokTree, [ent], default(Digest256), @[], err):
      return (false, default(Digest256), err)
  var fresh: seq[tuple[recipe: PlannedTreeRecipe, base: Digest256]]
  var body: seq[byte]
  body.putBytes32(plan.root)
  for recipe in plan.recipes:
    if recipe.oid notin ds.store.gitObjects256 or
       ds.store.gitObjects256[recipe.oid].lifecycle == olcReclaimed:
      let hint = ds.lastRecipeByDir.getOrDefault($int(sha1) & recipe.dir)
      var base = default(Digest256)
      if hint in ds.store.gitObjects256 and ds.store.gitObjects256[hint].kind == gokTree and
         ds.store.gitObjects256[hint].lifecycle != olcReclaimed:
        base = hint
      fresh.add((recipe, base))
  body.putU32BE(uint32(fresh.len))
  for (recipe, base) in fresh:
    if isZeroDigest(base):
      body.putTreeRecipe(recipe.oid, base, [], recipe.entries)
    else:
      body.putTreeRecipe(recipe.oid, base, ds.store.gitObjects256[base].treeEntries, recipe.entries)
  if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
    return (false, default(Digest256), "Checkpoint recipe frame exceeds MaxSlabPayloadBytes")
  # Flush earlier read touches before the write-barrier revival, matching replay order.
  ds.flushDirtyTouchesToWal()
  for (recipe, base) in fresh:
    checkDiskInvariant(ds.store.registerTreeRecipe(recipe.oid, recipe.entries), "Recipe preflight mismatch")
    if ds.store.gitObjects256[recipe.oid].isTreeRecipe:
      ds.store.gitObjects256[recipe.oid].recipeBase = base
      if recipe.oid in ds.packObjectLocs: # a retained delta base still has a slab record
        let meta = ds.packObjectLocs[recipe.oid]
        ds.store.setPackBlobDiskLoc(recipe.oid, meta.segId, meta.offset)
  for recipe in plan.recipes:
    ds.lastRecipeByDir[$int(sha1) & recipe.dir] = recipe.oid
  discard ds.store.reviveGitObjectClosure(plan.root)
  ds.queueWalFrame(walPublishTreeRecipes, body)
  ds.maybeAutoSync()
  (true, plan.root, "")

proc checkpointHandleTree*(ds: RoCaosDiskStore, handleId: string,
                           sha1: bool = false,
                           extraLeaves: openArray[GitTreeLeaf] = []): tuple[
                             ok: bool, root: Digest256, err: string] =
  ## Explicit boundary: streaming writes stay tree-free. The handle is not mutated or sealed.
  ## SHA-256 reuses existing handle blobs; SHA-1 stores a namespace-local copy of each leaf.
  if ds == nil or not ds.isOpen or handleId notin ds.store.handles or
     ds.store.handles[handleId].pinnedReducer != mrArgTreeCurry:
    return (false, default(Digest256), "Checkpoint requires an open ArgTree handle")
  var leaves = @extraLeaves
  var payloads: seq[seq[byte]]
  var paths: seq[string]
  let h = ds.store.handles[handleId]
  for path, ent in h.entries:
    if not ent.hasGitBlob: continue
    paths.add(path)
  paths.sort()
  for path in paths:
    let ent = h.entries[path]
    var oid = ent.gitBlobOid
    if sha1:
      var bytes: seq[byte]
      if not ds.store.resolveGitBlobBytes(ent.gitBlobOid, bytes):
        raiseDiskCorruption("Unreadable checkpoint leaf " & oidHex(ent.gitBlobOid))
      oid = gitObjectKey("blob", bytes, true).digest
      payloads.add(bytes)
    # Same path normalization as the handle's `.pack` export.
    leaves.add(GitTreeLeaf(path: path.split('/').filterIt(it.len > 0).join("/"),
                           mode: "100644", oid: oid))
  # Validate paths, namespaces, duplicates and gitlinks before posting SHA-1 leaf copies.
  let plan = planTreeRecipes(leaves, sha1)
  if not plan.ok: return (false, default(Digest256), plan.err)
  for leaf in extraLeaves:
    var err: string
    if not ds.store.validateParsedGitGraphClosureP2(gokTree,
         [GitTreeEntry(mode: leaf.mode, name: "leaf", childOid: leaf.oid)],
         default(Digest256), @[], err): return (false, default(Digest256), err)
  for bytes in payloads:
    let posted = ds.postGitObjectKeyed(gokBlob, bytes, true)
    checkDiskInvariant(posted.ok, "Failed to persist checkpoint leaf: " & posted.err)
  ds.publishTreeCheckpoint(leaves, sha1)

proc postRawGitObjectKeyed(ds: RoCaosDiskStore,
                           rawGitObject: openArray[byte],
                           sha1: bool): tuple[
                             ok: bool, oid256: Digest256, hex64: string, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if int64(rawGitObject.len) > MaxSlabPayloadBytes + 64'i64:
    return (false, default(Digest256), "", "Raw Git object exceeds MaxSlabPayloadBytes")
  let parsed = parseRawGitObjectHeader(rawGitObject)
  if not parsed.ok:
    return (false, default(Digest256), "", parsed.err)
  if int64(parsed.bodyLen) > MaxSlabPayloadBytes:
    return (false, default(Digest256), "", "Git object payload exceeds MaxSlabPayloadBytes")
  if parsed.bodyLen == 0:
    let empty: array[0, byte] = []
    return ds.postGitObjectKeyed(parsed.kind, empty, sha1)
  ds.postGitObjectKeyed(parsed.kind, rawGitObject.toOpenArray(parsed.bodyOffset, rawGitObject.high), sha1)

proc postGitObject256*(ds: RoCaosDiskStore,
                       kind: GitObjectKind,
                       content: openArray[byte]): tuple[
                         ok: bool, oid256: Digest256, hex64: string, err: string] =
  ## Persists a `blob`, `tree`, or `commit` body under its SHA-256 id.
  ds.postGitObjectKeyed(kind, content, sha1 = false)

proc postGitObject256*(ds: RoCaosDiskStore,
                       rawGitObject: openArray[byte]): tuple[
                         ok: bool, oid256: Digest256, hex64: string, err: string] =
  ## Parses canonical `<type> <size>\0<content>` and persists under full `256-bit` Git SHA-256.
  ds.postRawGitObjectKeyed(rawGitObject, sha1 = false)

proc probeGitObjectKeyed(ds: RoCaosDiskStore, oid256: Digest256,
                        countTouch: bool = false): GitObjectStatus =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let (status, advanced) = ds.store.probeGitObject256(oid256, countTouch = countTouch)
  if advanced:
    ds.dirtyTouchedInEpoch.incl(oid256)
    ds.maybeAutoSync()
  status

proc probeGitObject256*(ds: RoCaosDiskStore, oid256: Digest256,
                        countTouch: bool = false): GitObjectStatus =
  if isSha1Key(oid256):
    return gosMissing
  ds.probeGitObjectKeyed(oid256, countTouch = countTouch)

proc headGitObject256*(ds: RoCaosDiskStore, oid256: Digest256,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  let st = ds.probeGitObject256(oid256, countTouch = countTouch)
  if includeTombstoned:
    st in {gosLive, gosTombstonedRecoverable}
  else:
    st == gosLive

proc headGitObject256*(ds: RoCaosDiskStore, hex64: string,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  var oid: Digest256
  if not parseHexDigest256(hex64, oid):
    return false
  ds.headGitObject256(oid, countTouch = countTouch, includeTombstoned = includeTombstoned)

proc getGitObjectKeyed(ds: RoCaosDiskStore, oid256: Digest256,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let res = ds.store.getGitObject256InMemory(oid256, allowTombstoned = allowTombstoned, countTouch = countTouch)
  if res.epochAdvanced:
    ds.dirtyTouchedInEpoch.incl(oid256)
    ds.maybeAutoSync()
  (res.ok, res.kind, res.content, res.serializedGitObject)

proc getGitObject256*(ds: RoCaosDiskStore, oid256: Digest256,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  if isSha1Key(oid256):
    return
  ds.getGitObjectKeyed(oid256, allowTombstoned = allowTombstoned, countTouch = countTouch)

proc getGitObject256*(ds: RoCaosDiskStore, hex64: string,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  var oid: Digest256
  if not parseHexDigest256(hex64, oid):
    return
  ds.getGitObject256(oid, allowTombstoned = allowTombstoned, countTouch = countTouch)

proc pinGitRefKeyed(ds: RoCaosDiskStore, refName: string, targetOid256: Digest256,
                   expectedOldOid256: Digest256 = default(Digest256),
                   checkExpectedOld: bool = false): bool =
  ## Atomic compare-and-swap (`P8`) ref update persisted in `handles.wal` + `index.snap`.
  ## When `checkExpectedOld == true` and `expectedOldOid256` is all-zero, enforces create-if-absent.
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  if targetOid256 notin ds.store.gitObjects256 or
     ds.store.gitObjects256[targetOid256].lifecycle == olcReclaimed:
    return false

  if checkExpectedOld:
    if isZeroDigest(expectedOldOid256):
      if refName in ds.store.gitRefs256:
        return false
    else:
      if refName notin ds.store.gitRefs256 or ds.store.gitRefs256[refName] != expectedOldOid256:
        return false

  discard ds.store.reviveGitObjectClosure(targetOid256, ds.store.refParentBudget(refName))
  ds.store.gitRefs256[refName] = targetOid256

  var body: seq[byte]
  body.putString16(refName)
  body.putBytes32(targetOid256)
  ds.queueWalFrame(walPinGitRef256, body)
  ds.maybeAutoSync()
  true

proc unpinGitRefKeyed(ds: RoCaosDiskStore, refName: string,
                     expectedOldOid256: Digest256 = default(Digest256),
                     checkExpectedOld: bool = false): bool =
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  if refName notin ds.store.gitRefs256:
    return false
  if checkExpectedOld and ds.store.gitRefs256[refName] != expectedOldOid256:
    return false
  ds.store.gitRefs256.del(refName)
  var body: seq[byte]
  body.putString16(refName)
  ds.queueWalFrame(walUnpinGitRef256, body)
  ds.maybeAutoSync()
  true

func validRefName(refName: string): bool =
  refName.len > 0 and refName.len <= 1024 and '\0' notin refName

proc pinGitRef256*(ds: RoCaosDiskStore, refName: string, targetOid256: Digest256,
                   expectedOldOid256: Digest256 = default(Digest256),
                   checkExpectedOld: bool = false): bool =
  ## Atomic compare-and-swap (`P8`) ref update persisted in `handles.wal` + `index.snap`.
  ## When `checkExpectedOld == true` and `expectedOldOid256` is all-zero, enforces create-if-absent.
  if not validRefName(refName) or isSha1Key(targetOid256):
    return false
  ds.pinGitRefKeyed(refName, targetOid256, expectedOldOid256, checkExpectedOld)

proc unpinGitRef256*(ds: RoCaosDiskStore, refName: string,
                     expectedOldOid256: Digest256 = default(Digest256),
                     checkExpectedOld: bool = false): bool =
  if not validRefName(refName):
    return false
  ds.unpinGitRefKeyed(refName, expectedOldOid256, checkExpectedOld)

proc getGitRef256*(ds: RoCaosDiskStore, refName: string): tuple[ok: bool, oid256: Digest256, hex64: string] =
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  if not validRefName(refName) or refName notin ds.store.gitRefs256:
    return (false, default(Digest256), "")
  let oid = ds.store.gitRefs256[refName]
  (true, oid, digestToHex(oid))

# ---------------------------------------------------------------------------
# 9B. `40-Hex` Git SHA-1 `/object` & CAS Ref Operations (independent ref namespace)
# ---------------------------------------------------------------------------

proc postGitObject160*(ds: RoCaosDiskStore, kind: GitObjectKind,
                       content: openArray[byte]): tuple[
                         ok: bool, oid160: Digest160, hex40: string, err: string] =
  let res = ds.postGitObjectKeyed(kind, content, sha1 = true)
  (res.ok, narrowOid160(res.oid256), res.hex64, res.err)

proc postGitObject160*(ds: RoCaosDiskStore, rawGitObject: openArray[byte]): tuple[
                         ok: bool, oid160: Digest160, hex40: string, err: string] =
  let res = ds.postRawGitObjectKeyed(rawGitObject, sha1 = true)
  (res.ok, narrowOid160(res.oid256), res.hex64, res.err)

proc probeGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                        countTouch: bool = false): GitObjectStatus =
  ds.probeGitObjectKeyed(widenOid160(oid), countTouch = countTouch)

proc headGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  let st = ds.probeGitObject160(oid, countTouch = countTouch)
  st == gosLive or (includeTombstoned and st == gosTombstonedRecoverable)

proc headGitObject160*(ds: RoCaosDiskStore, hex40: string,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  var oid: Digest160
  parseHexDigest160(hex40, oid) and
    ds.headGitObject160(oid, countTouch = countTouch, includeTombstoned = includeTombstoned)

proc getGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  ds.getGitObjectKeyed(widenOid160(oid), allowTombstoned = allowTombstoned, countTouch = countTouch)

proc getGitObject160*(ds: RoCaosDiskStore, hex40: string,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  var oid: Digest160
  if not parseHexDigest160(hex40, oid):
    return
  ds.getGitObject160(oid, allowTombstoned = allowTombstoned, countTouch = countTouch)

func refExpect160(oid: Digest160): Digest256 =
  ## All-zero stays all-zero so that it keeps meaning "create only".
  if oid == default(Digest160): default(Digest256) else: widenOid160(oid)

proc pinGitRef160*(ds: RoCaosDiskStore, refName: string, target: Digest160,
                   expectedOld: Digest160 = default(Digest160),
                   checkExpectedOld: bool = false): bool =
  if not validRefName(refName):
    return false
  ds.pinGitRefKeyed(Sha1RefPrefix & refName, widenOid160(target),
                    refExpect160(expectedOld), checkExpectedOld)

proc deleteGitRef160*(ds: RoCaosDiskStore, refName: string,
                      expectedOld: Digest160 = default(Digest160),
                      checkExpectedOld: bool = false): bool =
  if not validRefName(refName):
    return false
  ds.unpinGitRefKeyed(Sha1RefPrefix & refName, refExpect160(expectedOld), checkExpectedOld)

proc getGitRef160*(ds: RoCaosDiskStore, refName: string): tuple[ok: bool, oid160: Digest160, hex40: string] =
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  let key = Sha1RefPrefix & refName
  if not validRefName(refName) or key notin ds.store.gitRefs256:
    return (false, default(Digest160), "")
  let oid = narrowOid160(ds.store.gitRefs256[key])
  (true, oid, digest160ToHex(oid))

# ---------------------------------------------------------------------------
# 10. Real Loopback UDP Datagram Transport (`RoCaosUdpEndpoint`)
# ---------------------------------------------------------------------------

proc newRoCaosUdpEndpoint*(overlayIpv6: OverlayIPv6,
                           bindHost: string = "127.0.0.1",
                           bindPort: Port = Port(0)): RoCaosUdpEndpoint =
  new(result)
  result.sock = newSocket(nativesockets.AF_INET, nativesockets.SOCK_DGRAM,
                          nativesockets.IPPROTO_UDP, buffered = false)
  let rawFd = result.sock.getFd()
  var bufBytes: cint = 1024 * 1024
  discard posix.setsockopt(rawFd, cint(SOL_SOCKET), cint(SO_RCVBUF),
                           addr bufBytes, SockLen(sizeof(cint)))
  discard posix.setsockopt(rawFd, cint(SOL_SOCKET), cint(SO_SNDBUF),
                           addr bufBytes, SockLen(sizeof(cint)))
  result.sock.bindAddr(bindPort, bindHost)
  let (actualHost, actualPort) = result.sock.getLocalAddr()
  result.host = actualHost
  result.port = actualPort
  result.overlayIpv6 = overlayIpv6
  result.isOpen = true

proc close*(ep: RoCaosUdpEndpoint) =
  if ep != nil and ep.isOpen:
    ep.sock.close()
    ep.isOpen = false

proc sendPacket*(sender: RoCaosUdpEndpoint, dstHost: string, dstPort: Port,
                 pkt: RoCaosPacket): int =
  doAssert sender.isOpen, "Sender UDP endpoint is closed"
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  let wirePayload = serializePacketPayload(pkt)
  doAssert wirePayload.len >= CellBytes and wirePayload.len <= MaxCellsPerPacket * CellBytes and
           (wirePayload.len mod CellBytes) == 0
  sender.sock.sendTo(dstHost, dstPort, wirePayload)
  inc sender.packetsSent
  sender.bytesSent += wirePayload.len
  wirePayload.len

proc tryRecvPacket*(receiver: RoCaosUdpEndpoint,
                    srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6)): tuple[
                      ok: bool, pkt: RoCaosPacket, senderHost: string, senderPort: Port, datagramBytes: int] =
  if receiver == nil or (not receiver.isOpen):
    raise newException(IOError, "Receiver UDP endpoint is closed")
  var buf = newString(2048)
  var fromHost = ""
  var fromPort: Port
  let n = receiver.sock.recvFrom(buf, 2048, fromHost, fromPort)
  if not isValidPacketPayloadLen(n):
    inc receiver.malformedDatagramsDropped
    return (false, default(RoCaosPacket), fromHost, fromPort, n)
  buf.setLen(n)
  let pkt = parsePacketPayload(buf, srcIpv6Hint, receiver.overlayIpv6)
  inc receiver.packetsReceived
  receiver.bytesReceived += n
  (true, pkt, fromHost, fromPort, n)

proc recvPacket*(receiver: RoCaosUdpEndpoint,
                 srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6)): tuple[
                   pkt: RoCaosPacket, senderHost: string, senderPort: Port, datagramBytes: int] =
  let res = receiver.tryRecvPacket(srcIpv6Hint = srcIpv6Hint)
  if not res.ok:
    raise newException(ValueError, "Invalid UDP RoCAOS datagram length: " & $res.datagramBytes)
  (res.pkt, res.senderHost, res.senderPort, res.datagramBytes)

proc recvAndIngestPacket*(receiver: RoCaosUdpEndpoint,
                          ds: RoCaosDiskStore,
                          handleId: string,
                          srcIpv6Hint: OverlayIPv6 = default(OverlayIPv6),
                          sealIngressIpv6: bool = true,
                          hlcBaseTick: uint64 = 0'u64): seq[ApplyResult] =
  let res = receiver.tryRecvPacket(srcIpv6Hint = srcIpv6Hint)
  if not res.ok:
    return @[]
  ds.ingestPacket(
    handleId = handleId,
    pkt = res.pkt,
    sealIngressIpv6 = sealIngressIpv6,
    hlcBaseTick = hlcBaseTick
  )

# ---------------------------------------------------------------------------
# 10. Durable `LtWorkspace` Operations, Sub-Handle Mounts, 3-Way Merge, Checkpoint & Rateless IBLT
# ---------------------------------------------------------------------------

proc encodeWorkspaceBatchWalBody(dstId: string, sha1: bool, delta: WorkspaceBatchDelta): seq[byte] =
  result = newSeqOfCap[byte](128 + (delta.putLeaves.len + delta.putMounts.len) * 64)
  result.putString16(dstId)
  result.add(if sha1: 1'u8 else: 0'u8)
  result.putString16(delta.cloneFromWorkspaceId)
  result.putBytes32(delta.expectedFinalStepId)
  result.putU32BE(uint32(delta.delMounts.len))
  for mp in delta.delMounts:
    result.putString16(mp)
  result.putU32BE(uint32(delta.delLeaves.len))
  for lp in delta.delLeaves:
    result.putString16(lp)
  result.putU32BE(uint32(delta.putLeaves.len))
  for item in delta.putLeaves:
    result.putString16(item.path)
    result.putString16(item.mode)
    result.putBytes32(item.oid)
  result.putU32BE(uint32(delta.putMounts.len))
  for item in delta.putMounts:
    result.putString16(item.prefix)
    result.putBytes32(item.childStepId)
    result.putString16(item.childHintId)

proc createWorkspace*(ds: RoCaosDiskStore, workspaceId: string,
                      sha1: bool = false): tuple[status: WorkspaceOpStatus, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let cr = ds.store.createWorkspace(workspaceId, sha1)
  if cr.status != wosOk:
    return (cr.status, cr.err)
  if cr.createdNew:
    ds.flushDirtyTouchesToWal()
    var body: seq[byte]
    body.putString16(workspaceId)
    body.add(if sha1: 1'u8 else: 0'u8)
    ds.queueWalFrame(walCreateWorkspace, body)
    ds.maybeAutoSync()
  (wosOk, "")

proc putWorkspaceLeaf*(ds: RoCaosDiskStore, workspaceId, path, mode: string,
                       oid: Digest256): tuple[status: WorkspaceOpStatus, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let pr = ds.store.putWorkspaceLeaf(workspaceId, path, mode, oid)
  if pr.status != wosOk:
    return pr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(workspaceId)
  body.putString16(path)
  body.putString16(mode)
  body.putBytes32(oid)
  ds.queueWalFrame(walWorkspacePutLeaf, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc deleteWorkspaceLeaf*(ds: RoCaosDiskStore, workspaceId, path: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let dr = ds.store.deleteWorkspaceLeaf(workspaceId, path)
  if dr.status != wosOk:
    return dr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(workspaceId)
  body.putString16(path)
  ds.queueWalFrame(walWorkspaceDeleteLeaf, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc mountWorkspaceSubhandle*(ds: RoCaosDiskStore, parentId, prefix, childId: string): tuple[
    status: WorkspaceOpStatus, childStepId: Digest256, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let mr = ds.store.mountWorkspaceSubhandle(parentId, prefix, childId)
  if mr.status != wosOk:
    return mr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(prefix)
  body.putString16(childId)
  body.putBytes32(mr.childStepId)
  ds.queueWalFrame(walWorkspaceMount, body)
  ds.maybeAutoSync()
  mr

proc unmountWorkspaceSubhandle*(ds: RoCaosDiskStore, parentId, prefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let ur = ds.store.unmountWorkspaceSubhandle(parentId, prefix)
  if ur.status != wosOk:
    return ur
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(prefix)
  ds.queueWalFrame(walWorkspaceUnmount, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc moveWorkspaceMount*(ds: RoCaosDiskStore, parentId, oldPrefix, newPrefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let mvr = ds.store.moveWorkspaceMount(parentId, oldPrefix, newPrefix)
  if mvr.status != wosOk:
    return mvr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(oldPrefix)
  body.putString16(newPrefix)
  ds.queueWalFrame(walWorkspaceMoveMount, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc tryGetWorkspaceStepId*(ds: RoCaosDiskStore, workspaceId: string,
                            outStepId: var Digest256): WorkspaceOpStatus =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.tryGetWorkspaceStepId(workspaceId, outStepId)

proc getWorkspaceStepId*(ds: RoCaosDiskStore, workspaceId: string): Digest256 =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.getWorkspaceStepId(workspaceId)

proc tryGetWorkspaceLtHash*(ds: RoCaosDiskStore, workspaceId: string,
                            outLtHash: var LtHash1024): WorkspaceOpStatus =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.tryGetWorkspaceLtHash(workspaceId, outLtHash)

proc getWorkspaceLtHash*(ds: RoCaosDiskStore, workspaceId: string): LtHash1024 =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.getWorkspaceLtHash(workspaceId)

proc mergeWorkspaces3Way*(ds: RoCaosDiskStore, baseId, branchAId, branchBId, dstId: string): tuple[
    status: WorkspaceOpStatus, stepId: Digest256, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var disjoint: bool
  var err: string
  let planSt = ds.store.planMergeWorkspaces3Way(baseId, branchAId, branchBId, dstId,
                                                sha1, delta, disjoint, err)
  if planSt != wosOk:
    return (planSt, default(Digest256), err)
  let body = encodeWorkspaceBatchWalBody(dstId, sha1, delta)
  if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
    return (wosInvalidArg, default(Digest256), "3-way merge WAL frame exceeds MaxSlabPayloadBytes")
  let expectedRing =
    if disjoint:
      ltHashMerge3Way(
        ds.store.workspaces[baseId].state.ltHash,
        ds.store.workspaces[branchAId].state.ltHash,
        ds.store.workspaces[branchBId].state.ltHash
      )
    else:
      ltHashZero()
  let appSt = ds.store.applyWorkspaceBatchDelta(dstId, sha1, delta, err)
  if appSt != wosOk:
    return (appSt, default(Digest256), err)
  if disjoint:
    doAssert ds.store.workspaces[dstId].state.ltHash == expectedRing
  ds.flushDirtyTouchesToWal()
  ds.queueWalFrame(walWorkspaceBatchApply, body)
  ds.maybeAutoSync()
  (wosOk, ds.store.workspaces[dstId].state.stepId(), "")

proc checkpointWorkspaceTreeStatus*(ds: RoCaosDiskStore, workspaceId: string): tuple[
    status: WorkspaceOpStatus, root: Digest256, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var leaves: seq[GitTreeLeaf]
  var sha1: bool
  var err: string
  let colSt = ds.store.collectSplicedWorkspaceLeaves(workspaceId, leaves, sha1, err)
  if colSt != wosOk:
    return (colSt, default(Digest256), err)
  let pub = ds.publishTreeCheckpoint(leaves, sha1)
  if not pub.ok:
    if pub.err.len >= 2 and pub.err[0..1] == "P2":
      return (wosClosure, default(Digest256), pub.err)
    return (wosInvalidArg, default(Digest256), pub.err)
  (wosOk, pub.root, "")

proc checkpointWorkspaceTree*(ds: RoCaosDiskStore, workspaceId: string): tuple[
    ok: bool, root: Digest256, err: string] =
  let res = ds.checkpointWorkspaceTreeStatus(workspaceId)
  (res.status == wosOk, res.root, res.err)

proc encodeWorkspaceRatelessIblt*(ds: RoCaosDiskStore, workspaceId: string,
                                  bucketCount: int,
                                  outWire: var seq[byte],
                                  outErr: var string): WorkspaceOpStatus =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.encodeWorkspaceRatelessIblt(workspaceId, bucketCount, outWire, outErr)

proc reconcileWorkspaceRatelessIblt*(ds: RoCaosDiskStore, localId: string,
                                     remoteWireBytes: openArray[byte],
                                     applyToLocal: bool): tuple[
                                       status: WorkspaceOpStatus,
                                       addedCount, removedCount: int,
                                       err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var added, removed: int
  var err: string
  let st = ds.store.planWorkspaceRatelessIbltReconcile(localId, remoteWireBytes,
                                                       sha1, delta, added, removed, err)
  if st != wosOk:
    return (st, 0, 0, err)
  if applyToLocal:
    let body = encodeWorkspaceBatchWalBody(localId, sha1, delta)
    if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
      return (wosInvalidArg, 0, 0, "Rateless IBLT batch WAL frame exceeds MaxSlabPayloadBytes")
    let appSt = ds.store.applyWorkspaceBatchDelta(localId, sha1, delta, err)
    if appSt != wosOk:
      return (appSt, 0, 0, err)
    ds.flushDirtyTouchesToWal()
    ds.queueWalFrame(walWorkspaceBatchApply, body)
    ds.maybeAutoSync()
  (wosOk, added, removed, "")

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
import ./[rocaos_crypto, rocaos_deflate, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk_ridx]
export rocaos_disk_ridx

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
  IndexSnapshotColdFlag = 0x80'u8
    ## On the ring-kind byte of `v6` / `v7`: the record table is followed by a section for the
    ## objects that are only in sealed `.ridx` indexes (`rocaos_disk_cold.nim`). The header is
    ## otherwise unchanged, for the scrubber; earlier builds refuse the unknown ring kind.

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

  RoCaosPostCommitError* = object of IOError
    ## A write batch is durable in the WAL (reopen replays it) and applied to the handle, but
    ## the maintenance after the commit failed. The handle stays usable.

  RoCaosPoisonedError* = object of IOError
    ## A write batch is durable in the WAL, but applying it to the in-memory index failed: the
    ## handle may disagree with the disk and refuses everything but `close`. Reopen the store.

  FaultPoint* = enum
    ## Post-commit failure points of a write batch; only `-d:rocaosFaultInjection` builds (tests)
    ## can arm one.
    fpNone, fpApplyBatch, fpRidxSeal, fpPostCommitSync, fpSnapshotWrite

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
    walPostGitBatch        = 24'u8
      ## A whole write batch in one frame: `u32` count, then per object a `u32` length and a
      ## `walPostGitObject256` body, then optionally the batch's ref updates. One frame tag makes
      ## objects and refs all-or-nothing on replay.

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

  ColdClass = object ## What a cold object's records hold beyond its `.ridx` entry
    lifecycle: uint8
    slabEntry: bool
    chainDepth, blobCreated, blobTombstoned, blobTouched: int32
    gitCreated, gitTombstoned, gitTouched: int32

  ColdSegment = ref object
    segId: uint32
    file: RidxFile
    mask: seq[uint8]    ## Per entry: which of the four tables hold it here
    classOf: seq[uint32]

  ColdTier = ref object
    segs: seq[ColdSegment] ## Ascending segment id
    classes: seq[ColdClass]
    classIds: Table[ColdClass, uint32]
    counts: array[4, int]
    graph: Table[Digest256, GitObject256Record] ## Bounded cache of parsed trees and commits
    load: proc(segId: uint32, offset: uint64, oid: Digest256, body: var seq[byte]): bool {.closure.}

  DeltaCandidate = tuple[oid: Digest256, len: int, sketch: DeltaSketch]

  DeltaCandidateTable = array[6, array[DeltaSizeBuckets, seq[DeltaCandidate]]]

  PlannedBase = object ## A record of the batch being committed, usable as a delta base
    body: seq[byte]
    depth: int

  StagedGitObject = object
    kind: GitObjectKind
    oid: Digest256
    body: seq[byte]
    treeEntries: seq[GitTreeEntry]
    commitTree: Digest256
    commitParents: seq[Digest256]

  WriteBatchStatus* = enum
    wbsOk
    wbsNoBatch   ## No batch is active, or one already is
    wbsInvalid   ## A malformed object, or a batch over a size limit
    wbsClosure   ## `P2`: a referenced object or delta base is missing or of the wrong kind
    wbsCorruption ## A damaged pack stream or stored delta base
    wbsRefConflict ## A staged ref update whose expected old value is stale
    wbsRefNotFound ## A staged delete, without expected value, of a ref that does not exist

  StagedRefOp = object
    key: string ## Key in `gitRefs256` (SHA-1 refs carry `Sha1RefPrefix`)
    isDelete, checkExpected: bool
    target, expected: Digest256

  WriteBatchState = ref object
    objects: seq[StagedGitObject]
    refOps: seq[StagedRefOp] ## At most one per ref
    refKeys: HashSet[string]
    index: Table[Digest256, int]
    bytes: int64
    failStatus: WriteBatchStatus ## Not `wbsOk`: rolled back, waiting for commit or abort
    failErr: string

  RoCaosDiskStore* = ref object
    batch: WriteBatchState ## `nil`: no active write batch
    writePoisoned: bool    ## A failed batch could not be undone on disk: no further writes
    poisoned*: bool        ## See `RoCaosPoisonedError`
    when defined(rocaosFaultInjection):
      injectFault*: FaultPoint ## One-shot: cleared when it fires
    deltaCandidates: DeltaCandidateTable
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
    readOnly*: bool ## Opened without the writer lock; nothing is ever written through it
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

    packObjectLocs*: TierTable[PackRecordMeta]
    packBlobLocs*: TierTable[PackSlabLoc]
    canonicalCellSpans*: Table[CanonicalC32, tuple[startIdx: uint64, count: uint16]]
    coordPathMap*: Table[tuple[handleId: string, coords: ArgTreeCoords5], string]

    activeOids: seq[Digest256] ## Records in the active segment
    unsealedOids: Table[uint32, seq[Digest256]] ## Records of sealed segments not yet indexed
    looseOids: HashSet[Digest256] ## Objects possibly read through cells or a tree recipe
    ridxSealed: Table[uint32, SealedSegment]
    ridxStamp: array[3, int]
    ridxHold: bool
    damagedSlabs: HashSet[uint32] ## Sealed segments open found damaged; never re-indexed
    cold: ColdTier
    snapColdSegs: HashSet[uint32] ## Segments that replay over the `index.snap` on disk may read
    pinnedHot: HashSet[uint32] ## Segments about to be unlinked
    ridxFilesWritten, ridxFilesRejected: int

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

proc checkNotPoisoned*(ds: RoCaosDiskStore) {.inline.} =
  if ds != nil and ds.poisoned:
    raise newException(RoCaosPoisonedError,
      "store handle is poisoned by a failed batch apply; close and reopen the store")

template faultAt(ds: RoCaosDiskStore, point: FaultPoint) =
  when defined(rocaosFaultInjection):
    if ds.injectFault == point:
      ds.injectFault = fpNone
      raise newException(IOError, "injected fault: " & $point)

include ./rocaos_disk_codec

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
                    objects: TierTable[GitObject256Record],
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
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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
  BatchRefSet = 1'u8 ## Ref update ops of a `walPostGitBatch` frame
  BatchRefDelete = 2'u8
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
  ds.checkNotPoisoned()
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

  if ds.cold != nil:
    ds.cold.load = proc(segId: uint32, offset: uint64, oid: Digest256, body: var seq[byte]): bool =
      weakDs.readPackContent(segId, offset, oid, body)

  ds.store.cellSpanLoader = proc(startIdx: uint64, count: uint16,
                                 outCells: var seq[RoCaosCell]): bool =
    weakDs.preadCellSpan(startIdx, count, outCells)

include ./rocaos_disk_audit

include ./rocaos_disk_cold

proc noteSnapshotSegments(ds: RoCaosDiskStore) =
  ## For the `index.snap` that describes the current tables: the segments that replay over it
  ## may read. Those holding keys it omits, and, for the omitted trees and commits (whose edges
  ## are parsed from their records), those holding the records their delta chains go through.
  ds.snapColdSegs.clear()
  if ds.cold == nil: return
  for s in ds.cold.segs:
    for i in 0 ..< s.file.len:
      if s.mask[i] == 0: continue
      ds.snapColdSegs.incl(s.segId)
      if (s.mask[i] and (1'u8 shl ColdGit)) == 0: continue
      let e = s.file.entry(i)
      if coldKindOf(e.kind) == gokBlob or not isDeltaKind(e.kind): continue
      var base = e.baseKey
      for _ in 0 .. MaxGitDeltaChainDepth:
        if base notin ds.packObjectLocs: break
        let meta = ds.packObjectLocs[base]
        ds.snapColdSegs.incl(meta.segId)
        if not isDeltaKind(meta.rpkKind): break
        base = meta.baseOid

include ./rocaos_disk_sealed

include ./rocaos_disk_snapshot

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
                                packObjectLocs: var TierTable[PackRecordMeta],
                                packBlobLocs: var TierTable[PackSlabLoc],
                                memStore: RoCaosStore) =
  ## Drops the records of reclaimed objects, except those a surviving record still deltas against
  ## (transitively): these stay on disk, counted and evacuated like any other record.
  var dead = initHashSet[Digest256]() ## A cold object is never reclaimed
  for oid in packObjectLocs.hot.keys:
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

proc noteRecordMoved(snapColdSegs: var HashSet[uint32], fromSeg, toSeg: uint32) {.inline.} =
  ## A record that leaves a segment which replay over `index.snap` may read takes that need with
  ## it (it may be the delta base of an omitted tree): compacting the destination must write a
  ## newer snapshot first, too.
  if fromSeg in snapColdSegs:
    snapColdSegs.incl(toSeg)

proc attachPackRecord(segments: var Table[uint32, PackSegmentInfo],
                      packObjectLocs: var TierTable[PackRecordMeta],
                      packBlobLocs: var TierTable[PackSlabLoc],
                      snapColdSegs: var HashSet[uint32],
                      oid: Digest256, meta: PackRecordMeta) =
  ## Makes `meta` the record of `oid`, moving the segment accounting off any older record.
  if oid in packObjectLocs:
    let prev = packObjectLocs[oid]
    if prev.segId == meta.segId and prev.offset == meta.offset:
      return
    snapColdSegs.noteRecordMoved(prev.segId, meta.segId)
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

proc physicalDeltaDepth(locs: TierTable[PackRecordMeta], oid: Digest256): int =
  ## Delta hops down to a full record, or `-1` if a record on the way is missing.
  var cur = oid
  while cur in locs and result <= MaxGitDeltaChainDepth:
    let meta = locs[cur]
    if not isDeltaKind(meta.rpkKind):
      return
    inc result
    cur = meta.baseOid
  -1

proc openExistingOrMinusOne(path: string, readOnly: bool): cint =
  let fd = posix.open(path.cstring, if readOnly: O_RDONLY else: O_RDWR)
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
                          maxWalSegmentBytes: int64 = DefaultMaxWalSegmentBytes,
                          readOnly: bool = false): RoCaosDiskStore =
  ## Opens (or creates) a rolling-segment `RoCaosDiskStore` in `dir`:
  ##   - Fast path (`index.snap` present & valid): restores in-memory index directly from `RIS1`
  ##     snapshot without reading or re-hashing historical slab bytes, scanning & replaying ONLY
  ##     post-snapshot tail records (`O(tail)` startup).
  ##   - Fallback / Cold path: scans `pack_delta.<seg>.slab`, `cells.slab`, and `handles.wal` from
  ##     byte `0`, truncating any power-cut torn tails, completing any WAL-committed unlinks,
  ##     removing uncommitted orphan future segments, and auditing 100% dependency closure.
  ##
  ## `readOnly` takes no lock and writes, truncates, creates and unlinks nothing: what the
  ## recovery would cut off is only left out of the in-memory view. The handle serves one
  ## snapshot reader and `close` (`openLockFreeReader`, which retries past a live writer).
  let clampedMaxSeg = max(MinMaxSegmentBytes, maxSegmentBytes)
  if not dirExists(dir):
    if readOnly:
      raise newException(IOError, "not a RoCAOS store: " & dir)
    createDir(dir)

  # Before anything is read or changed. Released by `close`, or here when the open fails.
  var lock: tuple[fd: cint, created: bool] = (cint(-1), false)
  if not readOnly:
    lock = acquireWriterLock(dir)
  var openSucceeded = false
  defer:
    if not openSucceeded and lock.fd >= 0:
      if lock.created: ## a refused open leaves the directory as it found it
        discard posix.unlink((dir / WriterLockFileName).cstring)
      discard c_flock(lock.fd, LOCK_UN)
      discard posix.close(lock.fd)

  # Discover existing `pack_delta.<seg>.slab` and stale `index.snap.tmp.*` files WITHOUT mutating
  # anything on disk prior to Phase 4 (so mid-file corruption refusal leaves 0 unlinks / 0 truncates).
  var staleTmpPaths: seq[string]
  var diskSegSizes = initTable[uint32, int64]()
  proc listSegments() =
    var found: seq[tuple[sid: uint32, path: string]]
    for kind, childPath in walkDir(dir):
      if kind == pcFile:
        let fname = extractFilename(childPath)
        if fname.startsWith(IndexSnapshotTmpPrefix) or fname.startsWith(CellsSlabTmpPrefix):
          staleTmpPaths.add(childPath)
        else:
          var sid: uint32
          if parsePackSegmentIdFromFileName(fname, sid):
            found.add((sid, childPath))
    # Newest first: a segment is complete before its successor has bytes.
    found.sort(proc(a, b: auto): int = cmp(b.sid, a.sid))
    for f in found:
      diskSegSizes[f.sid] = getFileSize(f.path)
  if not readOnly:
    listSegments()

  let cellsPath = dir / CellsSlabFileName
  let snapPath  = dir / IndexSnapshotFileName

  let createFlags = O_RDWR or O_CREAT
  var cellsFd = openExistingOrMinusOne(cellsPath, readOnly)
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
  var walListed: seq[tuple[id: uint32, path: string]]
  for kind, childPath in walkDir(dir):
    var id: uint32
    if kind == pcFile and parseWalSegmentIdFromFileName(extractFilename(childPath), id):
      walListed.add((id, childPath))
  walListed.sort(proc(a, b: auto): int = cmp(b.id, a.id))
  for (id, childPath) in walListed:
    let wfd = openExistingOrMinusOne(childPath, readOnly)
    if wfd >= 0:
      wal.fds[id] = wfd
      wal.sizes[id] = fdSizeChecked(wfd)
      origWalBytes += wal.sizes[id]
  if readOnly:
    if wal.fds.len == 0 or cellsFd < 0:
      raise newException(IOError, "not a RoCAOS store (no WAL or cells.slab): " & dir)
    listSegments()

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
      let sfd = posix.open(sPath.cstring, if readOnly: O_RDONLY else: O_RDWR)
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
  result.readOnly = readOnly
  result.ridxHold = readOnly ## no `.ridx` is ever sealed by a read-only handle
  result.maxWalSegmentBytes = max(MinMaxWalSegmentBytes, maxWalSegmentBytes)
  result.isOpen = true
  result.syncEveryCommit = syncEveryCommit
  result.snapshotEveryWalFrames = max(0, snapshotEveryWalFrames)

  var memStore: RoCaosStore
  var segments: Table[uint32, PackSegmentInfo]
  template packObjectLocs: untyped = result.packObjectLocs
  var packBlobLocs: TierTable[PackSlabLoc]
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
    result.cold = parsedSnap.cold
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
    result.noteSnapshotSegments()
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
    packObjectLocs = initTierTable[PackRecordMeta]()
    packBlobLocs = initTierTable[PackSlabLoc]()
    canonicalCellSpans = initTable[CanonicalC32, tuple[startIdx: uint64, count: uint16]]()
    coordPathMap = initTable[tuple[handleId: string, coords: ArgTreeCoords5], string]()
    result.cold = ColdTier()
    result.cold.attachColdTier(memStore, packObjectLocs, packBlobLocs)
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
  var pos = 0
  var replayOk = false
  var reqActiveSegId: uint32
  var reqPackEnd, reqCellsEnd: uint64

  template replayGitPost(subBodyEnd: int) =
    ## One `walPostGitObject256` body at `walBuf[pos ..< subBodyEnd]`; sets `replayOk`.
    if pos + 2 <= subBodyEnd:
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
          if pos == subBodyEnd and oid in memStore.gitObjects256 and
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
            if pos + 6 + 32 > subBodyEnd:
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
          if edgesParsedOk and pos < subBodyEnd:
            case gk
            of gokBlob:
              edgesParsedOk = false
            of gokTree:
              var teCnt: uint32
              if (not readU32BE(walBuf, pos, teCnt)) or
                 (not hasRemainingRecords(uint64(teCnt), 36, pos, subBodyEnd)):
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
                 (not hasRemainingRecords(uint64(pCnt), 32, pos, subBodyEnd)):
                edgesParsedOk = false
              else:
                walCommitParents = newSeq[Digest256](int(pCnt))
                for k in 0 ..< int(pCnt):
                  if not readBytesFixed[32](walBuf, pos, walCommitParents[k]):
                    edgesParsedOk = false
                    break

          if edgesParsedOk and pos == subBodyEnd:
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
                  attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, oid, recMeta)
                  result.segments = segments
                  if gk == gokBlob:
                    memStore.packBlobs.edit(oid).chainDepth = recDepth
                  replayOk = true
              elif segUnlinkedLater or haveRecord:
                var verr: string
                if memStore.validateParsedGitGraphClosureP2(
                     gk, walTreeEnts, walCommitTree, walCommitParents, verr):
                  memStore.registerGhostHistoricalGitPostForUnlinkedSeg(
                    gk, oid, int(uncompU32), walTreeEnts, walCommitTree, walCommitParents
                  )
                  attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, oid, recMeta)
                  result.segments = segments
                  if gk == gokBlob:
                    memStore.packBlobs.edit(oid).chainDepth = recDepth
                  replayOk = true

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

    pos = wOff + WalHeaderBytes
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
      result.cold.attachColdTier(memStore, packObjectLocs, packBlobLocs)
      result.attachLazyLoaders()
      configuredFromWal = true

    if usedSnapshot and result.segments.len == 0:
      result.segments = segments

    # Replay reads slab records lazily (tree and commit edges, delta bases), also ones appended
    # after the snapshot: everything this frame commits has to be readable.
    if op != walRollPackSegment and reqActiveSegId in segments and
       reqPackEnd > segments[reqActiveSegId].queuedEndOffset:
      segments[reqActiveSegId].committedBytes = reqPackEnd
      segments[reqActiveSegId].queuedEndOffset = reqPackEnd
      if reqActiveSegId in result.segments:
        result.segments[reqActiveSegId].committedBytes = reqPackEnd
        result.segments[reqActiveSegId].queuedEndOffset = reqPackEnd

    replayOk = false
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
                  result.snapColdSegs.noteRecordMoved(prev.segId, it.dstSeg)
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
                # The frame is authenticated and its cells were durable before it: a cell that
                # does not decode is damage, never a torn write (`canonicalC` asserts on it).
                for k, c in slice:
                  let info = inspectCell(c)
                  if not info.validAlphabet or not info.integrityOk:
                    raiseDiskCorruption("Corrupt cell " & $(cellStartIdx + uint64(k)) &
                                        " under a committed WAL frame")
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
                        attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, blobOid,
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
                            attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, blobOid,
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
                              attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, blobOid,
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
                            attachPackRecord(segments, packObjectLocs, packBlobLocs, result.snapColdSegs, blobOid,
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
        result.thawPartial()
        adjustSegCountersOnReclaim(segments, packObjectLocs, packBlobLocs, memStore)
        result.segments = segments
        var deadCells: seq[CanonicalC32]
        for c in canonicalCellSpans.keys:
          if c in memStore.objects and memStore.objects[c].lifecycle == olcReclaimed:
            deadCells.add(c)
        for c in deadCells: canonicalCellSpans.del(c)
        replayOk = true

    of walPostGitObject256:
      replayGitPost(bodyEnd)

    of walPostGitBatch:
      # The tag covers every object of the batch; a member that does not replay is refused as
      # corruption below, so a part of a batch is never opened.
      # Layout: u32 count, that many `walPostGitObject256` bodies, then optionally the ref
      # updates of the batch: u32 count > 0, each `u8 op | string16 key | [32B target]`.
      var cnt: uint32
      if readU32BE(walBuf, pos, cnt) and hasRemainingRecords(uint64(cnt), 46, pos, bodyEnd):
        replayOk = true
        for _ in 0'u32 ..< cnt:
          var len: uint32
          if not readU32BE(walBuf, pos, len) or int(len) > bodyEnd - pos:
            replayOk = false
            break
          let subEnd = pos + int(len)
          let before = replayOk
          replayOk = false
          replayGitPost(subEnd)
          replayOk = replayOk and before
          if not replayOk: break
        var refCount: uint32
        if replayOk and pos < bodyEnd:
          template bodySlice: untyped = walBuf.toOpenArray(0, bodyEnd - 1)
          replayOk = readU32BE(bodySlice, pos, refCount) and refCount > 0'u32 and
                     hasRemainingRecords(uint64(refCount), 3, pos, bodyEnd)
          for _ in 0'u32 ..< (if replayOk: refCount else: 0'u32):
            replayOk = false
            if pos >= bodyEnd: break
            let op = bodySlice[pos]
            inc pos
            var refName: string
            if not readString16(bodySlice, pos, refName): break
            if op == BatchRefSet:
              var targetOid: Digest256
              if not readBytesFixed[32](bodySlice, pos, targetOid) or
                 targetOid notin memStore.gitObjects256 or
                 memStore.gitObjects256[targetOid].lifecycle == olcReclaimed:
                break
              discard memStore.reviveGitObjectClosure(targetOid, memStore.refParentBudget(refName))
              memStore.gitRefs256[refName] = targetOid
            elif op == BatchRefDelete:
              memStore.gitRefs256.del(refName)
            else:
              break
            replayOk = true
        replayOk = replayOk and (cnt > 0'u32 or refCount > 0'u32) and pos == bodyEnd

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
            memStore.gitObjects256.edit(oid).recipeBase = baseOid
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
                walWorkspaceMoveMount, walWorkspaceBatchApply, walPostGitBatch]:
        # A complete authenticated recipe/workspace/batch frame is never an EOF tear. Inconsistent graph,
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
  for oid, meta in packObjectLocs.hot:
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
  for oid, meta in packObjectLocs.hot:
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
  var activeWalId: uint32
  var activeWalBytes: int64
  if readOnly:
    # The same view as below, without touching a file: uncommitted bytes are only left out.
    var last = 0
    for k in 1 ..< walChunks.len:
      if walChunks[k].bufStart < wOff: last = k
    activeWalId = walChunks[last].segId
    activeWalBytes = walChunks[last].fileStart + int64(wOff - walChunks[last].bufStart)
    report.hadTruncation = activeWalBytes != walChunks[last].size or last < walChunks.high or
                           origCellsBytes != targetCellsBytes
    for sid in existingSegIds:
      let sfd = openSegFds[sid]
      if sid > committedActiveSegId or (sid in segments and segments[sid].unlinked):
        discard posix.close(sfd)
        openSegFds.del(sid)
        if sid > committedActiveSegId:
          report.hadTruncation = true
          segments.del(sid)
        else:
          var seg = segments[sid]
          seg.fd = -1
          segments[sid] = seg
      elif sid in segments:
        let committed =
          if sid == committedActiveSegId: committedActivePackOffset
          else: segments[sid].committedBytes
        if int64(committed) != diskSegSizes[sid]: report.hadTruncation = true
        var seg = segments[sid]
        seg.fd = sfd
        seg.committedBytes = committed
        seg.queuedEndOffset = committed
        segments[sid] = seg
  else:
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
    activeWalId = walChunks[last].segId
    activeWalBytes = walChunks[last].fileStart + int64(wOff - walChunks[last].bufStart)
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

  result.walFramesSinceSnapshot = if readOnly: report.walRecordsReplayed else: 0
  if cleanSnapshot: ## otherwise the full closure was audited before Phase 4
    result.verifyCleanSnapshotFastClosure()
  result.walFd = wal.fds[activeWalId]
  for id, wfd in wal.fds:
    if id != activeWalId: discard posix.close(wfd)
  result.lockFd = lock.fd
  result.lockOwnerPid = getCurrentProcessId()
  openSucceeded = true
  result.ridxAttach()

proc close*(ds: RoCaosDiskStore, writeSnapshot: bool = false) =
  if ds != nil and ds.isOpen:
    try:
      if ds.poisoned or ds.readOnly:
        discard ## the index may lack part of the WAL: write neither `index.snap` nor frames
      elif writeSnapshot:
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
      if ds.cold != nil:
        ds.cold.segs.setLen(0) ## unmaps the indexes no reader holds
        ds.cold.graph.clear()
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
      ds.batch = nil ## an uncommitted write batch is dropped
      ds.ridxSealed.clear()
      # The loaders capture `ds`: drop the cycle so ARC builds free the store.
      ds.store.packPayloadLoader = nil
      ds.store.cellSpanLoader = nil
      ds.packFd = -1
      ds.isOpen = false

# ---------------------------------------------------------------------------
# 8. Rolling Slab Segments, Append-Only Transactions & Sparse Evacuation
# ---------------------------------------------------------------------------

include ./rocaos_disk_wal

include ./rocaos_disk_segments

proc registerHandle*(ds: RoCaosDiskStore, handleId: string,
                     pinnedReducer: MergeReducerKind,
                     ownerAcl: uint32): RoCaosHandle =
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
  ds.coordPathMap[(handleId, coords)] = path

proc resolvePathForCommit*(ds: RoCaosDiskStore, handleId: string,
                           coords: ArgTreeCoords5): string =
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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

  if commit.hasPlainPayload:
    ds.ridxNoteHandleBlob(gitBlobDigestOnly(commit.payload))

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
        ds.ridxNoteHandleBlob(uvTargetOid)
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
  ds.checkNotPoisoned()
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
  defer: ds.ridxNoteHandleBlob(gitBlobDigestOnly(fullPayload))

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
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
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

include ./rocaos_disk_gc

include ./rocaos_disk_backup

# ---------------------------------------------------------------------------
# 9. Direct `caosd` `/object` `256-Bit` Git Object & CAS Ref Operations
# ---------------------------------------------------------------------------

func encodeGitPostBody(kind: GitObjectKind, oid: Digest256, loc: PackSlabLoc, bodyLen: int,
                       rpkKind: uint8, payloadLen, depth: int, baseOid: Digest256,
                       treeEntries: seq[GitTreeEntry], commitTree: Digest256,
                       commitParents: seq[Digest256]): seq[byte] =
  ## The `walPostGitObject256` body of a newly written record.
  result.add(uint8(ord(kind)))
  result.add(if isFramedKind(rpkKind): 0x02'u8 else: 0x00'u8)
  result.putBytes32(oid)
  result.putU32BE(loc.segId)
  result.putU64BE(loc.offset)
  result.putU32BE(uint32(bodyLen))
  if isFramedKind(rpkKind):
    result.add(rpkKind)
    result.putU32BE(uint32(PackMinRecordBytes + payloadLen))
    result.add(uint8(depth))
    result.putBytes32(baseOid)
  case kind
  of gokBlob:
    discard
  of gokTree:
    result.putU32BE(uint32(treeEntries.len))
    for te in treeEntries:
      result.putString16(te.mode)
      result.putString16(te.name)
      result.putBytes32(te.childOid)
  of gokCommit:
    result.putBytes32(commitTree)
    result.putU32BE(uint32(commitParents.len))
    for p in commitParents:
      result.putBytes32(p)

func encodeGitReviveBody(kind: GitObjectKind, oid: Digest256, bodyLen: int): seq[byte] =
  result.add(uint8(ord(kind)))
  result.add(0x01'u8) ## reviveOnly flag
  result.putBytes32(oid)
  result.putU32BE(0'u32)
  result.putU64BE(0'u64)
  result.putU32BE(uint32(bodyLen))

proc frameGitRecord(ds: RoCaosDiskStore, kind: GitObjectKind, sha1: bool, oid256: Digest256,
                    bodyCopy: seq[byte], candidateTable: var DeltaCandidateTable,
                    planned: Table[Digest256, PlannedBase]): tuple[
                      rpkKind: uint8, payload: seq[byte], baseOid: Digest256, depth: int] =
  ## Picks how a new object is stored: zlib, or a delta against a recent similar object. Notes
  ## the object as a later candidate. `planned` holds the not yet written records of a batch.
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
        for cand in candidateTable[cls][b]:
          if cand.len <= bodyCopy.len * 4 and bodyCopy.len <= cand.len * 4:
            candidates.add(cand)
      var best: array[2, tuple[score, idx: int]]
      for i, cand in candidates:
        # Skip expired candidates before ranking; otherwise a dead recent match can displace
        # live matches from both bounded encoder probes.
        if cand.oid notin planned and
           (cand.oid notin ds.packObjectLocs or cand.oid notin ds.store.gitObjects256 or
            ds.store.gitObjects256[cand.oid].lifecycle != olcLive):
          continue
        let d = if cand.oid in planned: planned[cand.oid].depth
                else: physicalDeltaDepth(ds.packObjectLocs, cand.oid)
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
        var candDepth: int
        var baseBytes: seq[byte]
        if candOid in planned:
          candDepth = planned[candOid].depth
          if candDepth >= MaxGitDeltaChainDepth: continue
          baseBytes = planned[candOid].body
        else:
          if candOid notin ds.packObjectLocs or candOid notin ds.store.gitObjects256 or
             ds.store.gitObjects256[candOid].lifecycle != olcLive:
            continue
          candDepth = physicalDeltaDepth(ds.packObjectLocs, candOid)
          if kind == gokBlob and candOid in ds.store.packBlobs:
            candDepth = if candDepth < 0: -1
                        else: max(candDepth, ds.store.packBlobs[candOid].chainDepth)
          if candDepth < 0 or candDepth >= MaxGitDeltaChainDepth:
            continue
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
    candidateTable[cls][bucket].add((oid256, bodyCopy.len, sketch))
    if candidateTable[cls][bucket].len > DeltaCandidatesPerBucket:
      candidateTable[cls][bucket].delete(0)

  (rpkKind, payload, baseOid, depth)

proc postGitObjectNow(ds: RoCaosDiskStore,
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
      let body = encodeGitReviveBody(kind, oid256, content.len)
      ds.queueWalFrame(walPostGitObject256, body)
      ds.maybeAutoSync()
    elif touchAdv:
      ds.maybeAutoSync()
    return (true, oid256, hex64, "")

  var bodyCopy = newSeq[byte](content.len)
  for i in 0 ..< content.len:
    bodyCopy[i] = content[i]

  let (rpkKind, payload, baseOid, depth) =
    ds.frameGitRecord(kind, sha1, oid256, bodyCopy, ds.deltaCandidates,
                      initTable[Digest256, PlannedBase]())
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
    ds.store.packBlobs.edit(oid256).chainDepth = depth

  let walBody = encodeGitPostBody(kind, oid256, loc, bodyCopy.len, rpkKind, payload.len,
                                  depth, baseOid, treeEntries, commitTree, commitParents)
  ds.queueWalFrame(walPostGitObject256, walBody)
  ds.maybeAutoSync()
  (true, oid256, hex64, "")

func validRefName*(refName: string): bool =
  refName.len > 0 and refName.len <= 1024 and '\0' notin refName

include ./rocaos_disk_batch

proc publishTreeCheckpoint*(ds: RoCaosDiskStore, leaves: openArray[GitTreeLeaf],
                            sha1: bool = false): tuple[ok: bool, root: Digest256, err: string] =
  ## Publish a tree-free step from leaf references. Hash-consed recipes are stored only in WAL
  ## and RIS1 v4; no interior `RPK1` record is written. Use CAS refs to retain chosen steps.
  ds.checkNotPoisoned()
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
    ds.ridxNoteLoose(recipe.oid)
    checkDiskInvariant(ds.store.registerTreeRecipe(recipe.oid, recipe.entries), "Recipe preflight mismatch")
    if ds.store.gitObjects256[recipe.oid].isTreeRecipe:
      ds.store.gitObjects256.edit(recipe.oid).recipeBase = base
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
  ds.checkNotPoisoned()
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
    let posted = ds.postGitObjectNow(gokBlob, bytes, true) # part of the checkpoint, not of a batch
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
    if ds.batch != nil: ds.failWriteBatch(wbsInvalid, parsed.err)
    return (false, default(Digest256), "", parsed.err)
  if int64(parsed.bodyLen) > MaxSlabPayloadBytes:
    if ds.batch != nil: ds.failWriteBatch(wbsInvalid, "Git object payload exceeds MaxSlabPayloadBytes")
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
  ds.checkNotPoisoned()
  ds.postGitObjectKeyed(kind, content, sha1 = false)

proc postGitObject256*(ds: RoCaosDiskStore,
                       rawGitObject: openArray[byte]): tuple[
                         ok: bool, oid256: Digest256, hex64: string, err: string] =
  ## Parses canonical `<type> <size>\0<content>` and persists under full `256-bit` Git SHA-256.
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
  if isSha1Key(oid256):
    return gosMissing
  ds.probeGitObjectKeyed(oid256, countTouch = countTouch)

proc headGitObject256*(ds: RoCaosDiskStore, oid256: Digest256,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  ds.checkNotPoisoned()
  let st = ds.probeGitObject256(oid256, countTouch = countTouch)
  if includeTombstoned:
    st in {gosLive, gosTombstonedRecoverable}
  else:
    st == gosLive

proc headGitObject256*(ds: RoCaosDiskStore, hex64: string,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
  if isSha1Key(oid256):
    return
  ds.getGitObjectKeyed(oid256, allowTombstoned = allowTombstoned, countTouch = countTouch)

proc getGitObject256*(ds: RoCaosDiskStore, hex64: string,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  ds.checkNotPoisoned()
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

proc pinGitRef256*(ds: RoCaosDiskStore, refName: string, targetOid256: Digest256,
                   expectedOldOid256: Digest256 = default(Digest256),
                   checkExpectedOld: bool = false): bool =
  ## Atomic compare-and-swap (`P8`) ref update persisted in `handles.wal` + `index.snap`.
  ## When `checkExpectedOld == true` and `expectedOldOid256` is all-zero, enforces create-if-absent.
  ds.checkNotPoisoned()
  if not validRefName(refName) or isSha1Key(targetOid256):
    return false
  ds.pinGitRefKeyed(refName, targetOid256, expectedOldOid256, checkExpectedOld)

proc unpinGitRef256*(ds: RoCaosDiskStore, refName: string,
                     expectedOldOid256: Digest256 = default(Digest256),
                     checkExpectedOld: bool = false): bool =
  ds.checkNotPoisoned()
  if not validRefName(refName):
    return false
  ds.unpinGitRefKeyed(refName, expectedOldOid256, checkExpectedOld)

proc getGitRef256*(ds: RoCaosDiskStore, refName: string): tuple[ok: bool, oid256: Digest256, hex64: string] =
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
  let res = ds.postGitObjectKeyed(kind, content, sha1 = true)
  (res.ok, narrowOid160(res.oid256), res.hex64, res.err)

proc postGitObject160*(ds: RoCaosDiskStore, rawGitObject: openArray[byte]): tuple[
                         ok: bool, oid160: Digest160, hex40: string, err: string] =
  ds.checkNotPoisoned()
  let res = ds.postRawGitObjectKeyed(rawGitObject, sha1 = true)
  (res.ok, narrowOid160(res.oid256), res.hex64, res.err)

proc probeGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                        countTouch: bool = false): GitObjectStatus =
  ds.checkNotPoisoned()
  ds.probeGitObjectKeyed(widenOid160(oid), countTouch = countTouch)

proc headGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  ds.checkNotPoisoned()
  let st = ds.probeGitObject160(oid, countTouch = countTouch)
  st == gosLive or (includeTombstoned and st == gosTombstonedRecoverable)

proc headGitObject160*(ds: RoCaosDiskStore, hex40: string,
                       countTouch: bool = true,
                       includeTombstoned: bool = false): bool =
  ds.checkNotPoisoned()
  var oid: Digest160
  parseHexDigest160(hex40, oid) and
    ds.headGitObject160(oid, countTouch = countTouch, includeTombstoned = includeTombstoned)

proc getGitObject160*(ds: RoCaosDiskStore, oid: Digest160,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  ds.checkNotPoisoned()
  ds.getGitObjectKeyed(widenOid160(oid), allowTombstoned = allowTombstoned, countTouch = countTouch)

proc getGitObject160*(ds: RoCaosDiskStore, hex40: string,
                      allowTombstoned: bool = false,
                      countTouch: bool = true): tuple[
                        ok: bool, kind: GitObjectKind, content: seq[byte], serializedGitObject: seq[byte]] =
  ds.checkNotPoisoned()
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
  ds.checkNotPoisoned()
  if not validRefName(refName):
    return false
  ds.pinGitRefKeyed(Sha1RefPrefix & refName, widenOid160(target),
                    refExpect160(expectedOld), checkExpectedOld)

proc deleteGitRef160*(ds: RoCaosDiskStore, refName: string,
                      expectedOld: Digest160 = default(Digest160),
                      checkExpectedOld: bool = false): bool =
  ds.checkNotPoisoned()
  if not validRefName(refName):
    return false
  ds.unpinGitRefKeyed(Sha1RefPrefix & refName, refExpect160(expectedOld), checkExpectedOld)

proc gitRefSnapshot*(ds: RoCaosDiskStore): Table[string, Digest256] =
  ## A copy of every ref (SHA-1 ones under `Sha1RefPrefix`), for snapshot readers.
  ds.store.gitRefs256

proc getGitRef160*(ds: RoCaosDiskStore, refName: string): tuple[ok: bool, oid160: Digest160, hex40: string] =
  ds.checkNotPoisoned()
  doAssert ds.isOpen, "RoCaosDiskStore is closed"
  let key = Sha1RefPrefix & refName
  if not validRefName(refName) or key notin ds.store.gitRefs256:
    return (false, default(Digest160), "")
  let oid = narrowOid160(ds.store.gitRefs256[key])
  (true, oid, digest160ToHex(oid))

include ./rocaos_disk_pack

include ./rocaos_disk_udp

include ./rocaos_disk_workspaces

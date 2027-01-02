## Zero-Dependency Static C ABI / Rust FFI Entrypoint for `RoCAOS` (`librocaos.a` + `include/rocaos.h`).
##
## Compile into a standalone static archive with:
##   nim c --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release --passC:-fPIC \
##     --nimcache:/tmp/nimcache_rocaos_ffi -o:/tmp/librocaos.a src/rocaos_c_api.nim
##
## The same source builds `librocaos.so` with `--app:lib`; only the `rocaos_*` symbols are public.
##
## Thread-safety: calls on one `rocaos_store_t*` are single-writer and must be synchronized
## externally (e.g. `Mutex<RoCaosHandle>` in Rust `caosd`). `rocaos_reader_t*` handles are
## immutable snapshots that any thread may read without that lock (`rocaos_reader.nim`).

import std/[locks, sets, tables]
import ./[rocaos_crypto, rocaos_cell, rocaos_git_delta, rocaos_store, rocaos_disk, rocaos_reader]

when not (compileOption("threads") and defined(gcAtomicArc) and defined(useMalloc)):
  {.error: "build the C ABI with --threads:on --mm:atomicArc -d:useMalloc".}

when appType == "lib":
  import std/os
  {.passL: "-Wl,--version-script=" & quoteShell(currentSourcePath().parentDir / "rocaos_c_api.map").}

const
  ROCAOS_OK*                = 0'i32
  ROCAOS_ERR_INVALID_ARG*   = -1'i32
  ROCAOS_ERR_NOT_FOUND*     = -2'i32
  ROCAOS_ERR_CLOSURE*       = -3'i32
  ROCAOS_ERR_CAS_CONFLICT*  = -4'i32
  ROCAOS_ERR_IO*            = -5'i32
  ROCAOS_ERR_CORRUPTION*    = -6'i32
  ROCAOS_ERR_LOCKED*        = -7'i32
  ROCAOS_ERR_POST_COMMIT*   = -8'i32
  ROCAOS_ERR_POISONED*      = -9'i32

  ROCAOS_HEAD_MISSING*      = 0'i32
  ROCAOS_HEAD_LIVE*         = 1'i32
  ROCAOS_HEAD_TOMBSTONED*   = 2'i32

type
  CRocaosCompactionStats* {.bycopy.} = object
    segments_evaluated*: int32
    segments_compacted*: int32
    records_evacuated*: int32
    bytes_copied_forward*: int64
    bytes_reclaimed_on_disk*: int64

  CRocaosRecoveryInfo* {.bycopy.} = object
    had_truncation*: int32
    used_index_snapshot*: int32
    snapshot_fallback_used*: int32
    active_seg_id*: uint32
    active_segment_count*: int32
    wal_records_replayed*: int32

type CRocaosPackIngestInfo* {.bycopy.} = object
  object_count*: int32
  tag_count*: int32

static:
  doAssert sizeof(CRocaosPackIngestInfo) == 8
  doAssert sizeof(CRocaosCompactionStats) == 32
  doAssert sizeof(CRocaosRecoveryInfo) == 24

proc c_malloc(size: csize_t): pointer {.importc: "malloc", header: "<stdlib.h>".}
proc c_free(p: pointer) {.importc: "free", header: "<stdlib.h>".}

{.emit: """
#include <pthread.h>
void NimMain(void);
static pthread_once_t g_rocaos_nim_once = PTHREAD_ONCE_INIT;
static void rocaos_ensure_nim_init(void) {
    pthread_once(&g_rocaos_nim_once, NimMain);
}
""".}

proc rocaosEnsureNimInit() {.importc: "rocaos_ensure_nim_init", nodecl.}

var gLastErrorBuf {.threadvar.}: array[512, char]
var gLiveHandles: HashSet[pointer] # guarded by `gLiveLock`: stores may live on different threads
var gLiveLock: Lock
initLock(gLiveLock)

proc isLive(p: pointer): bool =
  {.cast(gcsafe).}:
    withLock gLiveLock:
      result = p in gLiveHandles

proc setLastError(msg: string) =
  let n = min(msg.len, gLastErrorBuf.len - 1)
  for i in 0 ..< n:
    gLastErrorBuf[i] = msg[i]
  gLastErrorBuf[n] = '\0'

proc clearLastError() {.inline.} =
  gLastErrorBuf[0] = '\0'

proc rocaos_last_error*(): cstring {.exportc: "rocaos_last_error", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  cast[cstring](addr gLastErrorBuf[0])

proc isPoisoned(storePtr: pointer): bool =
  ## For a live handle. Sets the diagnostic: every call but `rocaos_close` then returns
  ## `ROCAOS_ERR_POISONED`.
  result = cast[RoCaosDiskStore](storePtr).poisoned
  if result:
    setLastError("store handle is poisoned by a failed batch apply; close and reopen the store")

proc rocaos_open*(dir_path: cstring,
                  grace_epochs: int32,
                  max_segment_bytes: int64,
                  sync_every_commit: int32,
                  out_store: ptr pointer): int32 {.exportc: "rocaos_open", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if dir_path == nil or out_store == nil:
    setLastError("dir_path and out_store must be non-NULL")
    return ROCAOS_ERR_INVALID_ARG
  out_store[] = nil
  try:
    let dirStr = $dir_path
    if dirStr.len == 0:
      setLastError("dir_path must be non-empty")
      return ROCAOS_ERR_INVALID_ARG
    let segCap =
      if max_segment_bytes <= 0'i64: DefaultMaxSegmentBytes
      else: max_segment_bytes
    let grace = if grace_epochs <= 0'i32: 2 else: int(grace_epochs)
    let ds = openRoCaosDiskStore(
      dir = dirStr,
      graceEpochs = grace,
      syncEveryCommit = (sync_every_commit != 0'i32),
      maxSegmentBytes = segCap
    )
    GC_ref(ds)
    let rawPtr = cast[pointer](ds)
    withLock gLiveLock:
      gLiveHandles.incl(rawPtr)
    out_store[] = rawPtr
    return ROCAOS_OK
  except RoCaosLockedError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_LOCKED
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    out_store[] = nil
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    out_store[] = nil
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    out_store[] = nil
    return ROCAOS_ERR_IO

proc rocaos_set_max_wal_segment_bytes*(storePtr: pointer, max_bytes: int64): int32 {.
    exportc: "rocaos_set_max_wal_segment_bytes", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  let ds = cast[RoCaosDiskStore](storePtr)
  ds.maxWalSegmentBytes =
    if max_bytes <= 0'i64: DefaultMaxWalSegmentBytes
    else: max(MinMaxWalSegmentBytes, max_bytes)
  ROCAOS_OK

proc rocaos_close*(storePtr: pointer, write_snapshot: int32): int32 {.exportc: "rocaos_close", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or already-closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  withLock gLiveLock:
    gLiveHandles.excl(storePtr)
  let ds = cast[RoCaosDiskStore](storePtr)
  try:
    ds.close(writeSnapshot = (write_snapshot != 0'i32))
    result = ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    result = ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    result = ROCAOS_ERR_IO
  finally:
    GC_unref(ds)

proc rocaos_sync*(storePtr: pointer): int32 {.exportc: "rocaos_sync", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    ds.syncOrdered()
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_write_snapshot*(storePtr: pointer): int32 {.exportc: "rocaos_write_snapshot", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    ds.writeIndexSnapshot()
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_post_object_sha256*(storePtr: pointer,
                                raw_git_obj: ptr uint8,
                                raw_len: csize_t,
                                out_hex64: ptr char): int32 {.exportc: "rocaos_post_object_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or
     (raw_git_obj == nil and raw_len > 0) or out_hex64 == nil:
    setLastError("NULL or invalid argument to rocaos_post_object_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  if uint64(raw_len) > uint64(MaxSlabPayloadBytes):
    setLastError("Git object exceeds MaxSlabPayloadBytes (128 MiB)")
    return ROCAOS_ERR_INVALID_ARG
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var slice = newSeq[byte](int(raw_len))
    if raw_len > 0:
      copyMem(addr slice[0], raw_git_obj, int(raw_len))
    let res = ds.postGitObject256(slice)
    if not res.ok:
      setLastError(res.err)
      if res.err.len >= 2 and res.err[0] == 'P' and res.err[1] == '2':
        return ROCAOS_ERR_CLOSURE
      return ROCAOS_ERR_INVALID_ARG
    let dst = cast[ptr UncheckedArray[char]](out_hex64)
    for i in 0 ..< 64:
      dst[i] = res.hex64[i]
    dst[64] = '\0'
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

# ---------------------------------------------------------------------------
# Atomic write batches & Git Pack v2 ingestion
# ---------------------------------------------------------------------------

func batchStatusCode(status: WriteBatchStatus): int32 =
  case status
  of wbsOk: ROCAOS_OK
  of wbsNoBatch, wbsInvalid: ROCAOS_ERR_INVALID_ARG
  of wbsClosure: ROCAOS_ERR_CLOSURE
  of wbsCorruption: ROCAOS_ERR_CORRUPTION
  of wbsRefConflict: ROCAOS_ERR_CAS_CONFLICT
  of wbsRefNotFound: ROCAOS_ERR_NOT_FOUND

template onStore(storePtr: pointer, ds, body: untyped): int32 =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    ROCAOS_ERR_INVALID_ARG
  elif isPoisoned(storePtr):
    ROCAOS_ERR_POISONED
  else:
    try:
      let ds {.inject.} = cast[RoCaosDiskStore](storePtr)
      body
    except RoCaosPostCommitError as e:
      setLastError(e.msg)
      ROCAOS_ERR_POST_COMMIT
    except RoCaosPoisonedError as e:
      setLastError(e.msg)
      ROCAOS_ERR_POISONED
    except RoCaosCorruptionError as e:
      setLastError(e.msg)
      ROCAOS_ERR_CORRUPTION
    except CatchableError as e:
      setLastError(e.msg)
      ROCAOS_ERR_IO
    except Defect as e:
      setLastError(e.msg)
      ROCAOS_ERR_IO

proc rocaos_begin_batch*(storePtr: pointer): int32 {.exportc: "rocaos_begin_batch", cdecl, dynlib.} =
  onStore(storePtr, ds):
    if ds.beginWriteBatch(): ROCAOS_OK
    else:
      setLastError("a write batch is already active")
      ROCAOS_ERR_INVALID_ARG

proc rocaos_commit_batch*(storePtr: pointer): int32 {.exportc: "rocaos_commit_batch", cdecl, dynlib.} =
  onStore(storePtr, ds):
    let res = ds.commitWriteBatch()
    if res.status != wbsOk: setLastError(res.err)
    batchStatusCode(res.status)

proc rocaos_abort_batch*(storePtr: pointer): int32 {.exportc: "rocaos_abort_batch", cdecl, dynlib.} =
  onStore(storePtr, ds):
    if ds.abortWriteBatch(): ROCAOS_OK
    else:
      setLastError("no write batch is active")
      ROCAOS_ERR_INVALID_ARG

proc ingestPack(storePtr: pointer, pack: ptr uint8, packLen: csize_t,
                outInfo: ptr CRocaosPackIngestInfo, sha1: bool, staged = false): int32 =
  if outInfo != nil: outInfo[] = CRocaosPackIngestInfo()
  onStore(storePtr, ds):
    if pack == nil or packLen == 0 or uint64(packLen) > uint64(MaxWriteBatchBytes):
      setLastError("pack must be non-empty and at most MaxWriteBatchBytes")
      ROCAOS_ERR_INVALID_ARG
    else:
      let bytes = cast[ptr UncheckedArray[byte]](pack)
      template data: untyped = bytes.toOpenArray(0, int(packLen) - 1)
      let res =
        if staged:
          if sha1: ds.batchIngestGitPackSha1(data) else: ds.batchIngestGitPackSha256(data)
        else:
          if sha1: ds.ingestGitPackSha1(data) else: ds.ingestGitPackSha256(data)
      if res.status != wbsOk:
        setLastError(res.err)
      elif outInfo != nil:
        outInfo[] = CRocaosPackIngestInfo(object_count: int32(res.objectCount),
                                          tag_count: int32(res.tagCount))
      batchStatusCode(res.status)

proc rocaos_ingest_pack_sha1*(storePtr: pointer, pack: ptr uint8, pack_len: csize_t,
                              out_info: ptr CRocaosPackIngestInfo): int32 {.
    exportc: "rocaos_ingest_pack_sha1", cdecl, dynlib.} =
  ingestPack(storePtr, pack, pack_len, out_info, sha1 = true)

proc rocaos_ingest_pack_sha256*(storePtr: pointer, pack: ptr uint8, pack_len: csize_t,
                                out_info: ptr CRocaosPackIngestInfo): int32 {.
    exportc: "rocaos_ingest_pack_sha256", cdecl, dynlib.} =
  ingestPack(storePtr, pack, pack_len, out_info, sha1 = false)

proc rocaos_batch_ingest_pack_sha1*(storePtr: pointer, pack: ptr uint8, pack_len: csize_t,
                                    out_info: ptr CRocaosPackIngestInfo): int32 {.
    exportc: "rocaos_batch_ingest_pack_sha1", cdecl, dynlib.} =
  ingestPack(storePtr, pack, pack_len, out_info, sha1 = true, staged = true)

proc rocaos_batch_ingest_pack_sha256*(storePtr: pointer, pack: ptr uint8, pack_len: csize_t,
                                      out_info: ptr CRocaosPackIngestInfo): int32 {.
    exportc: "rocaos_batch_ingest_pack_sha256", cdecl, dynlib.} =
  ingestPack(storePtr, pack, pack_len, out_info, sha1 = false, staged = true)

proc parseRefOid(hex: cstring, sha1: bool, oid: var Digest256): bool =
  if sha1:
    var short: Digest160
    if not parseHexDigest160($hex, short):
      return false
    oid = widenOid160(short)
    return true
  parseHexDigest256($hex, oid)

proc stageRefUpdate(storePtr: pointer, refName, targetHex, expectedHex: cstring,
                    sha1, isDelete: bool): int32 =
  onStore(storePtr, ds):
    var target, old: Digest256
    let checkOld = expectedHex != nil
    var err = ""
    if refName == nil or (not isDelete and targetHex == nil):
      err = "NULL argument to a batch ref update"
    elif not isDelete and not parseRefOid(targetHex, sha1, target):
      err = "invalid target object id"
    elif checkOld and not (not isDelete and expectedHex[0] == '\0') and
         not parseRefOid(expectedHex, sha1, old):
      err = "invalid expected old object id"
    if err.len > 0:
      ds.rejectWriteBatch(err)
      setLastError(err)
      ROCAOS_ERR_INVALID_ARG
    else:
      let name = $refName
      let res =
        if sha1:
          let want = if old == default(Digest256): default(Digest160) else: narrowOid160(old)
          if isDelete: ds.batchDeleteRef160(name, want, checkOld)
          else: ds.batchCasRef160(name, narrowOid160(target), want, checkOld)
        else:
          if isDelete: ds.batchDeleteRef256(name, old, checkOld)
          else: ds.batchCasRef256(name, target, old, checkOld)
      if res.status != wbsOk: setLastError(res.err)
      batchStatusCode(res.status)

proc rocaos_batch_cas_ref_sha1*(storePtr: pointer, ref_name, target_hex40,
                                expected_old_hex40: cstring): int32 {.
    exportc: "rocaos_batch_cas_ref_sha1", cdecl, dynlib.} =
  stageRefUpdate(storePtr, ref_name, target_hex40, expected_old_hex40, true, false)

proc rocaos_batch_delete_ref_sha1*(storePtr: pointer, ref_name,
                                   expected_old_hex40: cstring): int32 {.
    exportc: "rocaos_batch_delete_ref_sha1", cdecl, dynlib.} =
  stageRefUpdate(storePtr, ref_name, nil, expected_old_hex40, true, true)

proc rocaos_batch_cas_ref_sha256*(storePtr: pointer, ref_name, target_hex64,
                                  expected_old_hex64: cstring): int32 {.
    exportc: "rocaos_batch_cas_ref_sha256", cdecl, dynlib.} =
  stageRefUpdate(storePtr, ref_name, target_hex64, expected_old_hex64, false, false)

proc rocaos_batch_delete_ref_sha256*(storePtr: pointer, ref_name,
                                     expected_old_hex64: cstring): int32 {.
    exportc: "rocaos_batch_delete_ref_sha256", cdecl, dynlib.} =
  stageRefUpdate(storePtr, ref_name, nil, expected_old_hex64, false, true)

proc rocaos_head_object_sha256*(storePtr: pointer,
                                hex64: cstring,
                                count_touch: int32): int32 {.exportc: "rocaos_head_object_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or hex64 == nil:
    setLastError("NULL or closed argument to rocaos_head_object_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var oid: Digest256
    if not parseHexDigest256($hex64, oid):
      setLastError("invalid 64-character SHA-256 hex string")
      return ROCAOS_ERR_INVALID_ARG
    let st = ds.probeGitObject256(oid, countTouch = (count_touch != 0'i32))
    case st
    of gosLive:
      return ROCAOS_HEAD_LIVE
    of gosTombstonedRecoverable:
      return ROCAOS_HEAD_TOMBSTONED
    of gosMissing, gosReclaimed:
      return ROCAOS_HEAD_MISSING
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_get_object_sha256*(storePtr: pointer,
                               hex64: cstring,
                               out_raw_git_obj: ptr ptr uint8,
                               out_raw_len: ptr csize_t,
                               out_obj_kind: ptr int32): int32 {.exportc: "rocaos_get_object_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or hex64 == nil or
     out_raw_git_obj == nil or out_raw_len == nil:
    setLastError("NULL or closed argument to rocaos_get_object_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  out_raw_git_obj[] = nil
  out_raw_len[] = 0
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var oid: Digest256
    if not parseHexDigest256($hex64, oid):
      setLastError("invalid 64-character SHA-256 hex string")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.getGitObject256(oid)
    if not res.ok:
      # A live id whose bytes cannot be read back is damage, not absence.
      if not isSha1Key(oid) and ds.probeGitObject256(oid, countTouch = false) == gosLive:
        setLastError("corrupt or unreadable bytes for live object " & $hex64)
        return ROCAOS_ERR_CORRUPTION
      setLastError("object not found or not live")
      return ROCAOS_ERR_NOT_FOUND
    let n = res.serializedGitObject.len
    let allocLen = max(1, n)
    let buf = c_malloc(csize_t(allocLen))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    if n > 0:
      copyMem(buf, unsafeAddr res.serializedGitObject[0], n)
    out_raw_git_obj[] = cast[ptr uint8](buf)
    out_raw_len[] = csize_t(n)
    if out_obj_kind != nil:
      out_obj_kind[] = int32(ord(res.kind))
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_free_buffer*(buf: pointer) {.exportc: "rocaos_free_buffer", cdecl, dynlib.} =
  if buf != nil:
    c_free(buf)

proc rocaos_cas_ref_sha256*(storePtr: pointer,
                            ref_name: cstring,
                            target_hex64: cstring,
                            expected_old_hex64: cstring): int32 {.exportc: "rocaos_cas_ref_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil or target_hex64 == nil:
    setLastError("NULL or closed argument to rocaos_cas_ref_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var targetOid: Digest256
    if not parseHexDigest256($target_hex64, targetOid):
      setLastError("invalid 64-character target_hex64")
      return ROCAOS_ERR_INVALID_ARG
    var checkOld = false
    var oldOid = default(Digest256)
    if expected_old_hex64 != nil:
      checkOld = true
      let oldStr = $expected_old_hex64
      if oldStr.len > 0:
        if not parseHexDigest256(oldStr, oldOid):
          setLastError("invalid 64-character expected_old_hex64")
          return ROCAOS_ERR_INVALID_ARG
    let refStr = $ref_name
    if isSha1Key(targetOid) or targetOid notin ds.store.gitObjects256 or
       ds.store.gitObjects256[targetOid].lifecycle == olcReclaimed:
      setLastError("P2 closure violation: ref target missing or reclaimed")
      return ROCAOS_ERR_CLOSURE
    if not ds.pinGitRef256(refStr, targetOid, expectedOldOid256 = oldOid, checkExpectedOld = checkOld):
      setLastError("CAS conflict updating ref " & refStr)
      return ROCAOS_ERR_CAS_CONFLICT
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_delete_ref_sha256*(storePtr: pointer,
                               ref_name: cstring,
                               expected_old_hex64: cstring): int32 {.exportc: "rocaos_delete_ref_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil:
    setLastError("NULL or closed argument to rocaos_delete_ref_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var checkOld = false
    var oldOid = default(Digest256)
    if expected_old_hex64 != nil:
      checkOld = true
      if not parseHexDigest256($expected_old_hex64, oldOid):
        setLastError("invalid 64-character expected_old_hex64")
        return ROCAOS_ERR_INVALID_ARG
    let refStr = $ref_name
    if refStr notin ds.store.gitRefs256:
      setLastError("ref not found: " & refStr)
      return ROCAOS_ERR_NOT_FOUND
    if not ds.unpinGitRef256(refStr, expectedOldOid256 = oldOid, checkExpectedOld = checkOld):
      setLastError("CAS conflict deleting ref " & refStr)
      return ROCAOS_ERR_CAS_CONFLICT
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_get_ref_sha256*(storePtr: pointer,
                            ref_name: cstring,
                            out_hex64: ptr char): int32 {.exportc: "rocaos_get_ref_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil or out_hex64 == nil:
    setLastError("NULL or closed argument to rocaos_get_ref_sha256")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let got = ds.getGitRef256($ref_name)
    if not got.ok:
      setLastError("ref not found")
      return ROCAOS_ERR_NOT_FOUND
    let dst = cast[ptr UncheckedArray[char]](out_hex64)
    for i in 0 ..< 64:
      dst[i] = got.hex64[i]
    dst[64] = '\0'
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_post_object_sha1*(storePtr: pointer,
                                raw_git_obj: ptr uint8,
                                raw_len: csize_t,
                                out_hex40: ptr char): int32 {.exportc: "rocaos_post_object_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or
     (raw_git_obj == nil and raw_len > 0) or out_hex40 == nil:
    setLastError("NULL or invalid argument to rocaos_post_object_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  if uint64(raw_len) > uint64(MaxSlabPayloadBytes):
    setLastError("Git object exceeds MaxSlabPayloadBytes (128 MiB)")
    return ROCAOS_ERR_INVALID_ARG
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var slice = newSeq[byte](int(raw_len))
    if raw_len > 0:
      copyMem(addr slice[0], raw_git_obj, int(raw_len))
    let res = ds.postGitObject160(slice)
    if not res.ok:
      setLastError(res.err)
      if res.err.len >= 2 and res.err[0] == 'P' and res.err[1] == '2':
        return ROCAOS_ERR_CLOSURE
      return ROCAOS_ERR_INVALID_ARG
    let dst = cast[ptr UncheckedArray[char]](out_hex40)
    for i in 0 ..< 40:
      dst[i] = res.hex40[i]
    dst[40] = '\0'
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_head_object_sha1*(storePtr: pointer,
                                hex40: cstring,
                                count_touch: int32): int32 {.exportc: "rocaos_head_object_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or hex40 == nil:
    setLastError("NULL or closed argument to rocaos_head_object_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var oid: Digest160
    if not parseHexDigest160($hex40, oid):
      setLastError("invalid 40-character SHA-1 hex string")
      return ROCAOS_ERR_INVALID_ARG
    let st = ds.probeGitObject160(oid, countTouch = (count_touch != 0'i32))
    case st
    of gosLive:
      return ROCAOS_HEAD_LIVE
    of gosTombstonedRecoverable:
      return ROCAOS_HEAD_TOMBSTONED
    of gosMissing, gosReclaimed:
      return ROCAOS_HEAD_MISSING
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_get_object_sha1*(storePtr: pointer,
                               hex40: cstring,
                               out_raw_git_obj: ptr ptr uint8,
                               out_raw_len: ptr csize_t,
                               out_obj_kind: ptr int32): int32 {.exportc: "rocaos_get_object_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or hex40 == nil or
     out_raw_git_obj == nil or out_raw_len == nil:
    setLastError("NULL or closed argument to rocaos_get_object_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  out_raw_git_obj[] = nil
  out_raw_len[] = 0
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var oid: Digest160
    if not parseHexDigest160($hex40, oid):
      setLastError("invalid 40-character SHA-1 hex string")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.getGitObject160(oid)
    if not res.ok:
      if ds.probeGitObject160(oid, countTouch = false) == gosLive:
        setLastError("corrupt or unreadable bytes for live object " & $hex40)
        return ROCAOS_ERR_CORRUPTION
      setLastError("object not found or not live")
      return ROCAOS_ERR_NOT_FOUND
    let n = res.serializedGitObject.len
    let allocLen = max(1, n)
    let buf = c_malloc(csize_t(allocLen))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    if n > 0:
      copyMem(buf, unsafeAddr res.serializedGitObject[0], n)
    out_raw_git_obj[] = cast[ptr uint8](buf)
    out_raw_len[] = csize_t(n)
    if out_obj_kind != nil:
      out_obj_kind[] = int32(ord(res.kind))
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_cas_ref_sha1*(storePtr: pointer,
                            ref_name: cstring,
                            target_hex40: cstring,
                            expected_old_hex40: cstring): int32 {.exportc: "rocaos_cas_ref_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil or target_hex40 == nil:
    setLastError("NULL or closed argument to rocaos_cas_ref_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var targetOid: Digest160
    if not parseHexDigest160($target_hex40, targetOid):
      setLastError("invalid 40-character target_hex40")
      return ROCAOS_ERR_INVALID_ARG
    var checkOld = false
    var oldOid = default(Digest160)
    if expected_old_hex40 != nil:
      checkOld = true
      let oldStr = $expected_old_hex40
      if oldStr.len > 0:
        if not parseHexDigest160(oldStr, oldOid):
          setLastError("invalid 40-character expected_old_hex40")
          return ROCAOS_ERR_INVALID_ARG
    let refStr = $ref_name
    let widened = widenOid160(targetOid)
    if widened notin ds.store.gitObjects256 or
       ds.store.gitObjects256[widened].lifecycle == olcReclaimed:
      setLastError("P2 closure violation: ref target missing or reclaimed")
      return ROCAOS_ERR_CLOSURE
    if not ds.pinGitRef160(refStr, targetOid, expectedOld = oldOid, checkExpectedOld = checkOld):
      setLastError("CAS conflict updating ref " & refStr)
      return ROCAOS_ERR_CAS_CONFLICT
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_delete_ref_sha1*(storePtr: pointer,
                               ref_name: cstring,
                               expected_old_hex40: cstring): int32 {.exportc: "rocaos_delete_ref_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil:
    setLastError("NULL or closed argument to rocaos_delete_ref_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var checkOld = false
    var oldOid = default(Digest160)
    if expected_old_hex40 != nil:
      checkOld = true
      if not parseHexDigest160($expected_old_hex40, oldOid):
        setLastError("invalid 40-character expected_old_hex40")
        return ROCAOS_ERR_INVALID_ARG
    let refStr = $ref_name
    if not ds.getGitRef160(refStr).ok:
      setLastError("ref not found: " & refStr)
      return ROCAOS_ERR_NOT_FOUND
    if not ds.deleteGitRef160(refStr, expectedOld = oldOid, checkExpectedOld = checkOld):
      setLastError("CAS conflict deleting ref " & refStr)
      return ROCAOS_ERR_CAS_CONFLICT
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_get_ref_sha1*(storePtr: pointer,
                            ref_name: cstring,
                            out_hex40: ptr char): int32 {.exportc: "rocaos_get_ref_sha1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or ref_name == nil or out_hex40 == nil:
    setLastError("NULL or closed argument to rocaos_get_ref_sha1")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let got = ds.getGitRef160($ref_name)
    if not got.ok:
      setLastError("ref not found")
      return ROCAOS_ERR_NOT_FOUND
    let dst = cast[ptr UncheckedArray[char]](out_hex40)
    for i in 0 ..< 40:
      dst[i] = got.hex40[i]
    dst[40] = '\0'
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_advance_epoch*(storePtr: pointer): int32 {.exportc: "rocaos_advance_epoch", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      return ROCAOS_ERR_INVALID_ARG
    ds.advanceEpoch()
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_gc_stage1*(storePtr: pointer, out_tombstoned: ptr int32): int32 {.exportc: "rocaos_gc_stage1", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      return ROCAOS_ERR_INVALID_ARG
    let n = ds.sweepGcStage1Tombstone()
    if out_tombstoned != nil:
      out_tombstoned[] = int32(n)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_gc_stage2*(storePtr: pointer, out_reclaimed: ptr int32): int32 {.exportc: "rocaos_gc_stage2", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      return ROCAOS_ERR_INVALID_ARG
    let n = ds.sweepGcStage2Reclaim()
    if out_reclaimed != nil:
      out_reclaimed[] = int32(n)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_compact_segments*(storePtr: pointer,
                              max_live_ratio: cdouble,
                              out_stats: ptr CRocaosCompactionStats): int32 {.exportc: "rocaos_compact_segments", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      return ROCAOS_ERR_INVALID_ARG
    let st = ds.compactSparseSegments(float(max_live_ratio))
    if out_stats != nil:
      out_stats[].segments_evaluated      = int32(st.segmentsEvaluated)
      out_stats[].segments_compacted      = int32(st.segmentsCompacted)
      out_stats[].records_evacuated       = int32(st.recordsEvacuated)
      out_stats[].bytes_copied_forward    = st.bytesCopiedForward
      out_stats[].bytes_reclaimed_on_disk = st.bytesReclaimedOnDisk
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_set_commit_horizon*(storePtr: pointer, max_parent_depth: int32): int32 {.
    exportc: "rocaos_set_commit_horizon", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      return ROCAOS_ERR_INVALID_ARG
    ds.setCommitHorizon(int(max_parent_depth))
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_get_commit_horizon*(storePtr: pointer, out_depth: ptr int32,
                                out_shallow: ptr int32): int32 {.
    exportc: "rocaos_get_commit_horizon", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr):
    setLastError("NULL or closed store handle")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  let ds = cast[RoCaosDiskStore](storePtr)
  if not ds.isOpen:
    return ROCAOS_ERR_INVALID_ARG
  if out_depth != nil: out_depth[] = int32(ds.store.commitHorizonDepth)
  if out_shallow != nil: out_shallow[] = int32(ord(ds.store.historyShallow))
  ROCAOS_OK

proc rocaos_get_recovery_info*(storePtr: pointer,
                               out_info: ptr CRocaosRecoveryInfo): int32 {.exportc: "rocaos_get_recovery_info", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or out_info == nil:
    setLastError("NULL or closed argument to rocaos_get_recovery_info")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    let rep = ds.lastRecovery
    out_info[].had_truncation          = (if rep.hadTruncation: 1'i32 else: 0'i32)
    out_info[].used_index_snapshot     = (if rep.usedIndexSnapshot: 1'i32 else: 0'i32)
    out_info[].snapshot_fallback_used  = (if rep.snapshotFallbackUsed: 1'i32 else: 0'i32)
    out_info[].active_seg_id           = ds.activeSegId
    out_info[].active_segment_count    = int32(ds.activeSegmentIds().len)
    out_info[].wal_records_replayed    = int32(rep.walRecordsReplayed)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

# Tree-free checkpoint boundary: the input is a flat path/leaf reference vector, not serialized
# interior Git objects. The same recipe path is used by Nim `checkpointHandleTree`.
type CRocaosTreeLeaf {.bycopy.} = object
  path: cstring
  mode: cstring
  oid_hex: cstring

proc rocaos_checkpoint_tree*(storePtr: pointer, sha1: int32,
                             leaves: ptr UncheckedArray[CRocaosTreeLeaf], leaf_count: csize_t,
                             out_hex: ptr char): int32 {.
                             exportc: "rocaos_checkpoint_tree", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or out_hex == nil or
     (leaves == nil and leaf_count > 0) or sha1 notin [0'i32, 1'i32] or
     uint64(leaf_count) > uint64(MaxSlabPayloadBytes div 36):
    setLastError("Invalid tree checkpoint arguments")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    var input: seq[GitTreeLeaf]
    for i in 0 ..< int(leaf_count):
      let leaf = leaves[i]
      if leaf.path == nil or leaf.mode == nil or leaf.oid_hex == nil:
        setLastError("NULL checkpoint leaf field")
        return ROCAOS_ERR_INVALID_ARG
      var oid: Digest256
      if sha1 == 1:
        var short: Digest160
        if not parseHexDigest160($leaf.oid_hex, short):
          setLastError("Invalid checkpoint SHA-1 leaf id")
          return ROCAOS_ERR_INVALID_ARG
        oid = widenOid160(short)
      elif not parseHexDigest256($leaf.oid_hex, oid) or isSha1Key(oid):
        setLastError("Invalid checkpoint SHA-256 leaf id")
        return ROCAOS_ERR_INVALID_ARG
      input.add(GitTreeLeaf(path: $leaf.path, mode: $leaf.mode, oid: oid))
    let ds = cast[RoCaosDiskStore](storePtr)
    let published = ds.publishTreeCheckpoint(input, sha1 == 1)
    if not published.ok:
      setLastError(published.err)
      if published.err.len >= 2 and published.err[0..1] == "P2": return ROCAOS_ERR_CLOSURE
      return ROCAOS_ERR_INVALID_ARG
    let text = oidHex(published.root)
    let dst = cast[ptr UncheckedArray[char]](out_hex)
    for i, ch in text: dst[i] = ch
    dst[text.len] = '\0'
    ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO

# ---------------------------------------------------------------------------
# Concurrent snapshot readers. Nothing below touches the store after `rocaos_reader_open` (except
# `rocaos_reader_apply_touches`, a writer call) or any global but the thread-local error buffer.
# ---------------------------------------------------------------------------

var gReaderErr {.threadvar.}: array[256, char]
var gReaderErrOwner {.threadvar.}: pointer

proc readerFail(reader: pointer, code: int32, msg: string): int32 =
  let n = min(msg.len, gReaderErr.len - 1)
  for i in 0 ..< n:
    gReaderErr[i] = msg[i]
  gReaderErr[n] = '\0'
  gReaderErrOwner = reader
  code

proc readerClear(reader: pointer) {.inline.} =
  gReaderErr[0] = '\0'
  gReaderErrOwner = reader

proc rocaos_reader_last_error*(reader: pointer): cstring {.exportc, cdecl, dynlib.} =
  if reader == nil or reader != gReaderErrOwner:
    return cstring""
  cast[cstring](addr gReaderErr[0])

proc rocaos_reader_open*(storePtr: pointer, out_reader: ptr pointer): int32 {.exportc, cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_reader != nil:
    out_reader[] = nil
  if storePtr == nil or not isLive(storePtr) or out_reader == nil:
    setLastError("NULL or closed argument to rocaos_reader_open")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let reader = openSnapshotReader(ds)
    GC_ref(reader)
    out_reader[] = cast[pointer](reader)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_reader_open_dir*(dirPath: cstring, out_reader: ptr pointer,
                             out_torn_tail: ptr int32): int32 {.exportc, cdecl, dynlib.} =
  ## A reader without a store handle: no lock, no write (`openLockFreeReader`).
  rocaosEnsureNimInit()
  clearLastError()
  if out_reader != nil:
    out_reader[] = nil
  if out_torn_tail != nil:
    out_torn_tail[] = 0
  if dirPath == nil or out_reader == nil or ($dirPath).len == 0:
    setLastError("NULL or empty argument to rocaos_reader_open_dir")
    return ROCAOS_ERR_INVALID_ARG
  try:
    let reader = openLockFreeReader($dirPath)
    GC_ref(reader)
    out_reader[] = cast[pointer](reader)
    if out_torn_tail != nil:
      out_torn_tail[] = int32(reader.tornTail)
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_reader_close*(readerPtr: pointer) {.exportc, cdecl, dynlib.} =
  if readerPtr == nil:
    return
  if gReaderErrOwner == readerPtr:
    gReaderErrOwner = nil
  let reader = cast[RoCaosSnapshotReader](readerPtr)
  reader.close()
  GC_unref(reader)

proc rocaos_reader_apply_touches*(storePtr: pointer, readerPtr: pointer): int32 {.exportc, cdecl, dynlib.} =
  ## Writer call: records the reader's HEAD/GET traffic as `P3` touches.
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or readerPtr == nil:
    setLastError("NULL or closed argument to rocaos_reader_apply_touches")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    for oid in cast[RoCaosSnapshotReader](readerPtr).touchedOids:
      if isSha1Key(oid):
        discard ds.probeGitObject160(narrowOid160(oid), countTouch = true)
      else:
        discard ds.probeGitObject256(oid, countTouch = true)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc readerHead(readerPtr: pointer, hex: cstring, sha1: bool): int32 =
  if readerPtr == nil or hex == nil:
    return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "NULL reader argument")
  readerClear(readerPtr)
  try:
    var oid: Digest256
    if not parseRefOid(hex, sha1, oid):
      return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "invalid hex object id")
    if not sha1 and isSha1Key(oid):
      return ROCAOS_HEAD_MISSING
    case cast[RoCaosSnapshotReader](readerPtr).headObject(oid)
    of gosLive: ROCAOS_HEAD_LIVE
    of gosTombstonedRecoverable: ROCAOS_HEAD_TOMBSTONED
    else: ROCAOS_HEAD_MISSING
  except CatchableError as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)
  except Defect as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)

proc readerGet(readerPtr: pointer, hex: cstring, sha1: bool, outObj: ptr ptr uint8,
               outLen: ptr csize_t, outKind: ptr int32): int32 =
  if outObj != nil: outObj[] = nil
  if outLen != nil: outLen[] = 0
  if readerPtr == nil or hex == nil or outObj == nil or outLen == nil:
    return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "NULL reader argument")
  readerClear(readerPtr)
  try:
    var oid: Digest256
    if not parseRefOid(hex, sha1, oid):
      return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "invalid hex object id")
    var kind: GitObjectKind
    var raw: seq[byte]
    var res: tuple[live, ok: bool]
    if sha1 or not isSha1Key(oid):
      try:
        res = cast[RoCaosSnapshotReader](readerPtr).readObject(oid, kind, raw)
      except Defect as e:
        # A decoder tripping over damaged bytes is damage.
        return readerFail(readerPtr, ROCAOS_ERR_CORRUPTION, e.msg)
    if not res.ok:
      if res.live:
        return readerFail(readerPtr, ROCAOS_ERR_CORRUPTION,
                          "corrupt or unreadable bytes for live object " & $hex)
      return readerFail(readerPtr, ROCAOS_ERR_NOT_FOUND, "object not found or not live")
    let buf = c_malloc(csize_t(max(1, raw.len)))
    if buf == nil:
      return readerFail(readerPtr, ROCAOS_ERR_IO, "malloc failed")
    if raw.len > 0:
      copyMem(buf, addr raw[0], raw.len)
    outObj[] = cast[ptr uint8](buf)
    outLen[] = csize_t(raw.len)
    if outKind != nil:
      outKind[] = int32(ord(kind))
    ROCAOS_OK
  except CatchableError as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)
  except Defect as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)

proc rocaos_reader_head_object_sha256*(reader: pointer, hex: cstring): int32 {.exportc, cdecl, dynlib.} =
  readerHead(reader, hex, false)

proc rocaos_reader_get_object_sha256*(reader: pointer, hex: cstring, outObj: ptr ptr uint8,
    outLen: ptr csize_t, outKind: ptr int32): int32 {.exportc, cdecl, dynlib.} =
  readerGet(reader, hex, false, outObj, outLen, outKind)

proc rocaos_reader_head_object_sha1*(reader: pointer, hex: cstring): int32 {.exportc, cdecl, dynlib.} =
  readerHead(reader, hex, true)

proc rocaos_reader_get_object_sha1*(reader: pointer, hex: cstring, outObj: ptr ptr uint8,
    outLen: ptr csize_t, outKind: ptr int32): int32 {.exportc, cdecl, dynlib.} =
  readerGet(reader, hex, true, outObj, outLen, outKind)

proc copyCString(dst: var openArray[char], s: string) =
  for i in 0 ..< min(s.len, dst.len - 1): dst[i] = s[i]

proc readerGetRef(readerPtr: pointer, refName: cstring, outHex: ptr char, sha1: bool): int32 =
  if readerPtr == nil or refName == nil or outHex == nil:
    return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "NULL reader argument")
  readerClear(readerPtr)
  try:
    let reader = cast[RoCaosSnapshotReader](readerPtr)
    var hex: string
    if sha1:
      let got = reader.getRef160($refName)
      if got.ok: hex = digest160ToHex(got.oid160)
    else:
      let got = reader.getRef256($refName)
      if got.ok: hex = digestToHex(got.oid256)
    if hex.len == 0:
      return readerFail(readerPtr, ROCAOS_ERR_NOT_FOUND, "ref not found")
    copyMem(outHex, addr hex[0], hex.len)
    cast[ptr UncheckedArray[char]](outHex)[hex.len] = '\0'
    ROCAOS_OK
  except CatchableError as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)
  except Defect as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)

proc rocaos_reader_get_ref_sha1*(reader: pointer, ref_name: cstring, out_hex40: ptr char): int32 {.
    exportc, cdecl, dynlib.} =
  readerGetRef(reader, ref_name, out_hex40, true)

proc rocaos_reader_get_ref_sha256*(reader: pointer, ref_name: cstring,
                                   out_hex64: ptr char): int32 {.exportc, cdecl, dynlib.} =
  readerGetRef(reader, ref_name, out_hex64, false)

type
  CRocaosRef {.bycopy.} = object
    name: cstring
    target_hex: array[65, char]
    is_sha1: int32

  CRocaosRefList {.bycopy.} = object
    count: uint64
    refs: ptr UncheckedArray[CRocaosRef]

static:
  doAssert sizeof(CRocaosRef) == 80
  doAssert sizeof(CRocaosRefList) == 16

proc rocaos_reader_list_refs*(readerPtr: pointer, outList: ptr CRocaosRefList): int32 {.
    exportc, cdecl, dynlib.} =
  rocaosEnsureNimInit()
  if outList != nil: zeroMem(outList, sizeof(CRocaosRefList))
  if readerPtr == nil or outList == nil:
    return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "NULL reader argument")
  readerClear(readerPtr)
  try:
    let refs = cast[RoCaosSnapshotReader](readerPtr).listRefs()
    if refs.len == 0: return ROCAOS_OK
    # One block: the array, then the names.
    var size = refs.len * sizeof(CRocaosRef)
    for r in refs: size += r.name.len + 1
    let buf = c_malloc(csize_t(size))
    if buf == nil:
      return readerFail(readerPtr, ROCAOS_ERR_IO, "malloc failed")
    zeroMem(buf, size)
    let arr = cast[ptr UncheckedArray[CRocaosRef]](buf)
    var at = cast[uint](buf) + uint(refs.len * sizeof(CRocaosRef))
    for i, r in refs:
      arr[i].name = cast[cstring](at)
      copyMem(cast[pointer](at), cstring(r.name), r.name.len)
      at += uint(r.name.len + 1)
      copyCString(arr[i].target_hex,
                  if r.sha1: digest160ToHex(narrowOid160(r.target)) else: digestToHex(r.target))
      arr[i].is_sha1 = int32(ord(r.sha1))
    outList.refs = arr
    outList.count = uint64(refs.len)
    ROCAOS_OK
  except CatchableError as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)
  except Defect as e:
    readerFail(readerPtr, ROCAOS_ERR_IO, e.msg)

proc rocaos_ref_list_free*(list: ptr CRocaosRefList) {.exportc, cdecl, dynlib.} =
  if list != nil and list.refs != nil:
    c_free(list.refs)
    list.refs = nil
    list.count = 0

# ---------------------------------------------------------------------------
# Online scrub and hot backup
# ---------------------------------------------------------------------------

type
  CRocaosScrubFinding {.bycopy.} = object
    seg_id: uint32
    reserved: uint32
    offset: uint64
    oid_hex: array[72, char]
    failure_kind: array[32, char]

  CRocaosScrubReport {.bycopy.} = object
    segments_checked, ridx_checked, records_verified, cells_verified, finding_count: uint64
    findings: ptr UncheckedArray[CRocaosScrubFinding]

  CRocaosBackupStats {.bycopy.} = object
    files_linked, files_copied: uint32
    bytes_linked, bytes_copied: uint64
    active_seg_id, reserved: uint32
    active_seg_bytes, cells_count: uint64

static:
  doAssert sizeof(CRocaosScrubFinding) == 120
  doAssert sizeof(CRocaosScrubReport) == 48
  doAssert sizeof(CRocaosBackupStats) == 48

proc exportScrub(report: ScrubReport, outReport: ptr CRocaosScrubReport): int32 =
  outReport.segments_checked = uint64(report.segmentsChecked)
  outReport.ridx_checked = uint64(report.ridxChecked)
  outReport.records_verified = uint64(report.recordsVerified)
  outReport.cells_verified = uint64(report.cellsVerified)
  if report.ok: return ROCAOS_OK
  let size = report.findings.len * sizeof(CRocaosScrubFinding)
  let buf = cast[ptr UncheckedArray[CRocaosScrubFinding]](c_malloc(csize_t(size)))
  if buf == nil:
    setLastError("malloc failed")
    return ROCAOS_ERR_IO
  zeroMem(buf, size)
  for i, f in report.findings:
    buf[i].seg_id = f.segId
    buf[i].offset = f.offset
    if f.oid != default(Digest256): copyCString(buf[i].oid_hex, oidHex(f.oid))
    copyCString(buf[i].failure_kind, $f.kind)
  outReport.findings = buf
  outReport.finding_count = uint64(report.findings.len)
  let first = report.findings[0]
  setLastError("scrub found " & $report.findings.len & " damaged location(s), first " &
               $first.kind & " at " & $first.segId & ":" & $first.offset)
  ROCAOS_ERR_CORRUPTION

proc rocaos_reader_scrub*(readerPtr: pointer, outReport: ptr CRocaosScrubReport): int32 {.
    exportc, cdecl, dynlib.} =
  ## Takes no lock. Its diagnostic is in `rocaos_last_error`.
  rocaosEnsureNimInit()
  clearLastError()
  if outReport != nil: zeroMem(outReport, sizeof(CRocaosScrubReport))
  if readerPtr == nil or outReport == nil:
    setLastError("NULL argument to rocaos_reader_scrub")
    return ROCAOS_ERR_INVALID_ARG
  try:
    exportScrub(cast[RoCaosSnapshotReader](readerPtr).scrub(), outReport)
  except CatchableError as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO

type
  CRocaosDoctorSegment {.bycopy.} = object
    seg_id: uint32
    cold: int32
    bytes, live_bytes, tombstoned_bytes, dead_bytes: uint64

  CRocaosDoctorReport {.bycopy.} = object
    live_objects, tombstoned_objects, reclaimed_objects, cold_tier_objects: uint64
    wal_segments, wal_tail_frames, wal_bytes: uint64
    cells_bytes, cells_allocated_bytes, cells_reclaimable_bytes: uint64
    commit_horizon, would_tombstone, tombstoned_unreachable: uint64
    segments_compactable, reclaimable_bytes: uint64
    index_snapshot, shallow, scrubbed, healthy: int32
    segment_count: uint64
    segments: ptr UncheckedArray[CRocaosDoctorSegment]
    scrub: CRocaosScrubReport
    error_count: uint64
    errors: ptr UncheckedArray[cstring]

static:
  doAssert sizeof(CRocaosDoctorSegment) == 40
  doAssert sizeof(CRocaosDoctorReport) == 216

proc rocaos_doctor_report_free*(report: ptr CRocaosDoctorReport) {.exportc, cdecl, dynlib.} =
  if report == nil: return
  if report.segments != nil: c_free(report.segments)
  if report.scrub.findings != nil: c_free(report.scrub.findings)
  if report.errors != nil: c_free(report.errors)
  report.segments = nil
  report.segment_count = 0
  report.scrub.findings = nil
  report.scrub.finding_count = 0
  report.errors = nil
  report.error_count = 0

proc exportDoctor(d: DoctorReport, o: ptr CRocaosDoctorReport): int32 =
  o.live_objects = uint64(d.liveObjects)
  o.tombstoned_objects = uint64(d.tombstonedObjects)
  o.reclaimed_objects = uint64(d.reclaimedObjects)
  o.cold_tier_objects = uint64(d.coldTierObjects)
  o.wal_segments = uint64(d.walSegments)
  o.wal_tail_frames = uint64(d.walTailFrames)
  o.wal_bytes = d.walBytes
  o.cells_bytes = d.cellsBytes
  o.cells_allocated_bytes = d.cellsAllocatedBytes
  o.cells_reclaimable_bytes = d.cellsReclaimableBytes
  o.commit_horizon = uint64(d.commitHorizon)
  o.would_tombstone = uint64(d.wouldTombstone)
  o.tombstoned_unreachable = uint64(d.tombstonedUnreachable)
  o.segments_compactable = uint64(d.segmentsCompactable)
  o.reclaimable_bytes = d.reclaimableBytes
  o.index_snapshot = int32(ord(d.indexSnapshot))
  o.shallow = int32(ord(d.shallow))
  o.scrubbed = int32(ord(d.scrubbed))
  o.healthy = int32(ord(d.healthy))
  if d.segments.len > 0:
    let buf = c_malloc(csize_t(d.segments.len * sizeof(CRocaosDoctorSegment)))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    o.segments = cast[ptr UncheckedArray[CRocaosDoctorSegment]](buf)
    for i, s in d.segments:
      o.segments[i] = CRocaosDoctorSegment(seg_id: s.segId, cold: int32(ord(s.cold)),
        bytes: s.bytes, live_bytes: s.liveBytes, tombstoned_bytes: s.tombstonedBytes,
        dead_bytes: s.deadBytes)
    o.segment_count = uint64(d.segments.len)
  if d.errors.len > 0:
    var size = d.errors.len * sizeof(cstring)
    for e in d.errors: size += e.len + 1
    let buf = c_malloc(csize_t(size))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    zeroMem(buf, size)
    o.errors = cast[ptr UncheckedArray[cstring]](buf)
    var at = cast[uint](buf) + uint(d.errors.len * sizeof(cstring))
    for i, e in d.errors:
      o.errors[i] = cast[cstring](at)
      copyMem(cast[pointer](at), cstring(e), e.len)
      at += uint(e.len + 1)
    o.error_count = uint64(d.errors.len)
  result = exportScrub(d.scrub, addr o.scrub)
  if result == ROCAOS_OK and not d.healthy:
    setLastError("doctor found damage: " & d.errors[0])
    result = ROCAOS_ERR_CORRUPTION

proc rocaos_reader_doctor*(readerPtr: pointer, full_scrub: int32,
                           outReport: ptr CRocaosDoctorReport): int32 {.exportc, cdecl, dynlib.} =
  ## Takes no lock and writes nothing. Its diagnostic is in `rocaos_last_error`.
  rocaosEnsureNimInit()
  clearLastError()
  if outReport != nil: zeroMem(outReport, sizeof(CRocaosDoctorReport))
  if readerPtr == nil or outReport == nil:
    setLastError("NULL argument to rocaos_reader_doctor")
    return ROCAOS_ERR_INVALID_ARG
  try:
    let report = cast[RoCaosSnapshotReader](readerPtr).doctor(fullScrub = full_scrub != 0'i32)
    result = exportDoctor(report, outReport)
    if result == ROCAOS_ERR_IO: rocaos_doctor_report_free(outReport)
  except CatchableError as e:
    rocaos_doctor_report_free(outReport)
    setLastError(e.msg)
    result = ROCAOS_ERR_IO
  except Defect as e:
    rocaos_doctor_report_free(outReport)
    setLastError(e.msg)
    result = ROCAOS_ERR_IO

proc rocaos_scrub_dir*(dirPath: cstring, outReport: ptr CRocaosScrubReport): int32 {.
    exportc, cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if outReport != nil: zeroMem(outReport, sizeof(CRocaosScrubReport))
  if dirPath == nil or outReport == nil:
    setLastError("NULL argument to rocaos_scrub_dir")
    return ROCAOS_ERR_INVALID_ARG
  try:
    exportScrub(scrubDir($dirPath), outReport)
  except CatchableError as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO

proc rocaos_scrub_report_free*(report: ptr CRocaosScrubReport) {.exportc, cdecl, dynlib.} =
  if report != nil and report.findings != nil:
    c_free(report.findings)
    report.findings = nil
    report.finding_count = 0

proc rocaos_hot_backup*(storePtr: pointer, dstDir: cstring,
                        outStats: ptr CRocaosBackupStats): int32 {.exportc, cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if outStats != nil: zeroMem(outStats, sizeof(CRocaosBackupStats))
  if storePtr == nil or not isLive(storePtr) or dstDir == nil or dstDir[0] == '\0':
    setLastError("NULL or closed argument to rocaos_hot_backup")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let st = ds.hotBackup($dstDir)
    if outStats != nil:
      outStats[] = CRocaosBackupStats(
        files_linked: uint32(st.filesLinked), files_copied: uint32(st.filesCopied),
        bytes_linked: uint64(st.bytesLinked), bytes_copied: uint64(st.bytesCopied),
        active_seg_id: st.activeSegId, active_seg_bytes: st.activeSegBytes,
        cells_count: st.cellsCount)
    ROCAOS_OK
  except ValueError as e:
    setLastError(e.msg)
    ROCAOS_ERR_INVALID_ARG
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    ROCAOS_ERR_IO

# ---------------------------------------------------------------------------
# First-Class `LtHash1024` Workspaces, Sub-Handle Mounts, 3-Way Merge & Rateless IBLT
# ---------------------------------------------------------------------------

func mapWorkspaceStatus(st: WorkspaceOpStatus): int32 {.inline.} =
  case st
  of wosOk:         ROCAOS_OK
  of wosInvalidArg: ROCAOS_ERR_INVALID_ARG
  of wosNotFound:   ROCAOS_ERR_NOT_FOUND
  of wosClosure:    ROCAOS_ERR_CLOSURE
  of wosConflict:   ROCAOS_ERR_CAS_CONFLICT
  of wosCorruption: ROCAOS_ERR_CORRUPTION

proc rocaos_workspace_create*(storePtr: pointer,
                              workspace_id: cstring,
                              sha1: int32): int32 {.
                              exportc: "rocaos_workspace_create", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or sha1 notin [0'i32, 1'i32]:
    setLastError("Invalid arguments to rocaos_workspace_create")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.createWorkspace($workspace_id, sha1 == 1'i32)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_put_leaf*(storePtr: pointer,
                                workspace_id: cstring,
                                path: cstring,
                                mode: cstring,
                                oid_hex: cstring): int32 {.
                                exportc: "rocaos_workspace_put_leaf", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or
     path == nil or mode == nil or oid_hex == nil:
    setLastError("NULL or closed argument to rocaos_workspace_put_leaf")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let wid = $workspace_id
    if not isValidWorkspaceId(wid):
      setLastError("Invalid workspace_id")
      return ROCAOS_ERR_INVALID_ARG
    if wid notin ds.store.workspaces:
      setLastError("Workspace not found: " & wid)
      return ROCAOS_ERR_NOT_FOUND
    let sha1 = ds.store.workspaces[wid].state.sha1Namespace
    var oid: Digest256
    if sha1:
      var short: Digest160
      if not parseHexDigest160($oid_hex, short):
        setLastError("Invalid 40-hex SHA-1 leaf OID")
        return ROCAOS_ERR_INVALID_ARG
      oid = widenOid160(short)
    else:
      if not parseHexDigest256($oid_hex, oid) or isSha1Key(oid):
        setLastError("Invalid 64-hex SHA-256 leaf OID")
        return ROCAOS_ERR_INVALID_ARG
    let res = ds.putWorkspaceLeaf(wid, $path, $mode, oid)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_delete_leaf*(storePtr: pointer,
                                   workspace_id: cstring,
                                   path: cstring): int32 {.
                                   exportc: "rocaos_workspace_delete_leaf", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or path == nil:
    setLastError("NULL or closed argument to rocaos_workspace_delete_leaf")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.deleteWorkspaceLeaf($workspace_id, $path)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_mount*(storePtr: pointer,
                             parent_workspace_id: cstring,
                             prefix: cstring,
                             child_workspace_id: cstring): int32 {.
                             exportc: "rocaos_workspace_mount", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or parent_workspace_id == nil or
     prefix == nil or child_workspace_id == nil:
    setLastError("NULL or closed argument to rocaos_workspace_mount")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.mountWorkspaceSubhandle($parent_workspace_id, $prefix, $child_workspace_id)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_unmount*(storePtr: pointer,
                               parent_workspace_id: cstring,
                               prefix: cstring): int32 {.
                               exportc: "rocaos_workspace_unmount", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or parent_workspace_id == nil or prefix == nil:
    setLastError("NULL or closed argument to rocaos_workspace_unmount")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.unmountWorkspaceSubhandle($parent_workspace_id, $prefix)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_move_mount*(storePtr: pointer,
                                  parent_workspace_id: cstring,
                                  old_prefix: cstring,
                                  new_prefix: cstring): int32 {.
                                  exportc: "rocaos_workspace_move_mount", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or parent_workspace_id == nil or
     old_prefix == nil or new_prefix == nil:
    setLastError("NULL or closed argument to rocaos_workspace_move_mount")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.moveWorkspaceMount($parent_workspace_id, $old_prefix, $new_prefix)
    if res.status != wosOk:
      setLastError(res.err)
    return mapWorkspaceStatus(res.status)
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_step_id*(storePtr: pointer,
                               workspace_id: cstring,
                               out_step_hex64: ptr char): int32 {.
                               exportc: "rocaos_workspace_step_id", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or out_step_hex64 == nil:
    setLastError("NULL or closed argument to rocaos_workspace_step_id")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var sid: Digest256
    let st = ds.tryGetWorkspaceStepId($workspace_id, sid)
    if st != wosOk:
      setLastError("Workspace not found or invalid workspace_id")
      return mapWorkspaceStatus(st)
    let hex = digestToHex(sid)
    let dst = cast[ptr UncheckedArray[char]](out_step_hex64)
    for i in 0 ..< 64:
      dst[i] = hex[i]
    dst[64] = '\0'
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_merge_3way*(storePtr: pointer,
                                  base_id: cstring,
                                  branch_a_id: cstring,
                                  branch_b_id: cstring,
                                  dst_id: cstring,
                                  out_step_hex64: ptr char): int32 {.
                                  exportc: "rocaos_workspace_merge_3way", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or base_id == nil or branch_a_id == nil or
     branch_b_id == nil or dst_id == nil or out_step_hex64 == nil:
    setLastError("NULL or closed argument to rocaos_workspace_merge_3way")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.mergeWorkspaces3Way($base_id, $branch_a_id, $branch_b_id, $dst_id)
    if res.status != wosOk:
      setLastError(res.err)
      return mapWorkspaceStatus(res.status)
    let hex = digestToHex(res.stepId)
    let dst = cast[ptr UncheckedArray[char]](out_step_hex64)
    for i in 0 ..< 64:
      dst[i] = hex[i]
    dst[64] = '\0'
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_checkpoint_tree*(storePtr: pointer,
                                       sha1: int32,
                                       workspace_id: cstring,
                                       out_root_hex: ptr char): int32 {.
                                       exportc: "rocaos_workspace_checkpoint_tree", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or
     out_root_hex == nil or sha1 notin [0'i32, 1'i32]:
    setLastError("NULL, closed, or invalid argument to rocaos_workspace_checkpoint_tree")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let wid = $workspace_id
    if not isValidWorkspaceId(wid):
      setLastError("Invalid workspace_id")
      return ROCAOS_ERR_INVALID_ARG
    if wid notin ds.store.workspaces:
      setLastError("Workspace not found: " & wid)
      return ROCAOS_ERR_NOT_FOUND
    if ds.store.workspaces[wid].state.sha1Namespace != (sha1 == 1'i32):
      setLastError("Requested checkpoint hash namespace mismatches workspace namespace")
      return ROCAOS_ERR_INVALID_ARG
    let res = ds.checkpointWorkspaceTreeStatus(wid)
    if res.status != wosOk:
      setLastError(res.err)
      return mapWorkspaceStatus(res.status)
    let text = oidHex(res.root)
    let dst = cast[ptr UncheckedArray[char]](out_root_hex)
    for i, ch in text:
      dst[i] = ch
    dst[text.len] = '\0'
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_iblt_encode*(storePtr: pointer,
                                   workspace_id: cstring,
                                   bucket_count: csize_t,
                                   out_sketch_buf: ptr ptr uint8,
                                   out_sketch_len: ptr csize_t): int32 {.
                                   exportc: "rocaos_workspace_iblt_encode", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_sketch_buf != nil: out_sketch_buf[] = nil
  if out_sketch_len != nil: out_sketch_len[] = 0
  if storePtr == nil or not isLive(storePtr) or workspace_id == nil or
     out_sketch_buf == nil or out_sketch_len == nil or
     bucket_count == 0 or uint64(bucket_count) > uint64(MaxRatelessBuckets):
    setLastError("Invalid arguments to rocaos_workspace_iblt_encode")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var wire: seq[byte]
    var err: string
    let st = ds.encodeWorkspaceRatelessIblt($workspace_id, int(bucket_count), wire, err)
    if st != wosOk:
      setLastError(err)
      return mapWorkspaceStatus(st)
    let buf = c_malloc(csize_t(max(1, wire.len)))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    if wire.len > 0:
      copyMem(buf, addr wire[0], wire.len)
    out_sketch_buf[] = cast[ptr uint8](buf)
    out_sketch_len[] = csize_t(wire.len)
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_workspace_iblt_reconcile*(storePtr: pointer,
                                      local_workspace_id: cstring,
                                      remote_sketch_buf: ptr uint8,
                                      remote_sketch_len: csize_t,
                                      apply_to_local: int32,
                                      out_added_count: ptr int32,
                                      out_removed_count: ptr int32): int32 {.
                                      exportc: "rocaos_workspace_iblt_reconcile", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_added_count != nil: out_added_count[] = 0
  if out_removed_count != nil: out_removed_count[] = 0
  if storePtr == nil or not isLive(storePtr) or local_workspace_id == nil or
     (remote_sketch_buf == nil and remote_sketch_len > 0) or
     uint64(remote_sketch_len) > uint64(MaxSlabPayloadBytes):
    setLastError("Invalid arguments to rocaos_workspace_iblt_reconcile")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var wire = newSeq[byte](int(remote_sketch_len))
    if remote_sketch_len > 0:
      copyMem(addr wire[0], remote_sketch_buf, int(remote_sketch_len))
    let res = ds.reconcileWorkspaceRatelessIblt($local_workspace_id, wire, apply_to_local != 0'i32)
    if res.status != wosOk:
      setLastError(res.err)
      return mapWorkspaceStatus(res.status)
    if out_added_count != nil:
      out_added_count[] = int32(res.addedCount)
    if out_removed_count != nil:
      out_removed_count[] = int32(res.removedCount)
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

# ---------------------------------------------------------------------------
# Phase 5 Rotary Packet Cells (`P = 83`), `uvDeltaPut` & Git Pack v2 Export
# ---------------------------------------------------------------------------

proc stripGitObjectHeader(rawGitObj: openArray[byte], expectedKind: string,
                          outBody: var seq[byte]): bool =
  var nulIdx = -1
  for i in 0 ..< min(rawGitObj.len, 64):
    if rawGitObj[i] == 0'u8:
      nulIdx = i
      break
  if nulIdx <= expectedKind.len + 1:
    return false
  for i in 0 ..< expectedKind.len:
    if char(rawGitObj[i]) != expectedKind[i]:
      return false
  if char(rawGitObj[expectedKind.len]) != ' ':
    return false
  let bodyLen = rawGitObj.len - (nulIdx + 1)
  outBody = newSeq[byte](bodyLen)
  if bodyLen > 0:
    copyMem(addr outBody[0], unsafeAddr rawGitObj[nulIdx + 1], bodyLen)
  true

proc rocaos_create_git_delta*(base_buf: ptr uint8,
                              base_len: csize_t,
                              target_buf: ptr uint8,
                              target_len: csize_t,
                              out_delta_buf: ptr ptr uint8,
                              out_delta_len: ptr csize_t): int32 {.
                              exportc: "rocaos_create_git_delta", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_delta_buf != nil: out_delta_buf[] = nil
  if out_delta_len != nil: out_delta_len[] = 0
  if out_delta_buf == nil or out_delta_len == nil or
     (base_buf == nil and base_len > 0) or
     (target_buf == nil and target_len > 0) or
     uint64(base_len) > uint64(MaxSlabPayloadBytes) or
     uint64(target_len) > uint64(MaxSlabPayloadBytes):
    setLastError("Invalid arguments to rocaos_create_git_delta")
    return ROCAOS_ERR_INVALID_ARG
  try:
    var baseSeq = newSeq[byte](int(base_len))
    if base_len > 0:
      copyMem(addr baseSeq[0], base_buf, int(base_len))
    var targetSeq = newSeq[byte](int(target_len))
    if target_len > 0:
      copyMem(addr targetSeq[0], target_buf, int(target_len))
    let delta = createGitDelta(baseSeq, targetSeq)
    let buf = c_malloc(csize_t(max(1, delta.len)))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    if delta.len > 0:
      copyMem(buf, unsafeAddr delta[0], delta.len)
    out_delta_buf[] = cast[ptr uint8](buf)
    out_delta_len[] = csize_t(delta.len)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_apply_delta_put*(storePtr: pointer,
                             sha1: int32,
                             base_oid_hex: cstring,
                             delta_buf: ptr uint8,
                             delta_len: csize_t,
                             out_target_hex: cstring): int32 {.
                             exportc: "rocaos_apply_delta_put", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_target_hex != nil:
    cast[ptr UncheckedArray[char]](out_target_hex)[0] = '\0'
  if storePtr == nil or not isLive(storePtr) or base_oid_hex == nil or
     out_target_hex == nil or (sha1 != 0'i32 and sha1 != 1'i32) or
     delta_buf == nil or delta_len < 2 or
     uint64(delta_len) > uint64(MaxSlabPayloadBytes):
    setLastError("Invalid arguments to rocaos_apply_delta_put")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    var baseRaw: seq[byte]
    if sha1 == 1'i32:
      var b160: Digest160
      if not parseHexDigest160($base_oid_hex, b160):
        setLastError("Invalid 40-hex SHA-1 base_oid_hex")
        return ROCAOS_ERR_INVALID_ARG
      let got = ds.getGitObject160(b160)
      if not got.ok:
        if ds.probeGitObject160(b160, countTouch = false) == gosLive:
          setLastError("Corrupt stored base blob " & $base_oid_hex)
          return ROCAOS_ERR_CORRUPTION
        setLastError("Missing base blob " & $base_oid_hex)
        return ROCAOS_ERR_CLOSURE
      if got.kind != gokBlob or not stripGitObjectHeader(got.serializedGitObject, "blob", baseRaw):
        setLastError("Base object is not a Git blob")
        return ROCAOS_ERR_CLOSURE
    else:
      var b256: Digest256
      if not parseHexDigest256($base_oid_hex, b256) or isSha1Key(b256):
        setLastError("Invalid 64-hex SHA-256 base_oid_hex")
        return ROCAOS_ERR_INVALID_ARG
      let got = ds.getGitObject256(b256)
      if not got.ok:
        if ds.probeGitObject256(b256, countTouch = false) == gosLive:
          setLastError("Corrupt stored base blob " & $base_oid_hex)
          return ROCAOS_ERR_CORRUPTION
        setLastError("Missing base blob " & $base_oid_hex)
        return ROCAOS_ERR_CLOSURE
      if got.kind != gokBlob or not stripGitObjectHeader(got.serializedGitObject, "blob", baseRaw):
        setLastError("Base object is not a Git blob")
        return ROCAOS_ERR_CLOSURE

    var deltaSeq = newSeq[byte](int(delta_len))
    copyMem(addr deltaSeq[0], delta_buf, int(delta_len))
    var targetBody: seq[byte]
    if not applyGitDelta(baseRaw, deltaSeq, targetBody, MaxSlabPayloadBytes):
      setLastError("Invalid gitformat-pack(5) delta stream against base blob")
      return ROCAOS_ERR_CORRUPTION

    let dst = cast[ptr UncheckedArray[char]](out_target_hex)
    if sha1 == 1'i32:
      let posted = ds.postGitObject160(gokBlob, targetBody)
      if not posted.ok:
        setLastError(posted.err)
        return ROCAOS_ERR_IO
      for i, ch in posted.hex40: dst[i] = ch
      dst[posted.hex40.len] = '\0'
    else:
      let posted = ds.postGitObject256(gokBlob, targetBody)
      if not posted.ok:
        setLastError(posted.err)
        return ROCAOS_ERR_IO
      for i, ch in posted.hex64: dst[i] = ch
      dst[posted.hex64.len] = '\0'
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc verifyClosureForPackExport(ds: RoCaosDiskStore, roots: seq[Digest256], sha1: bool): int32 =
  var seen = initHashSet[Digest256]()
  var stack = roots
  while stack.len > 0:
    let oid = stack.pop()
    if oid in seen:
      continue
    seen.incl(oid)
    if oid notin ds.store.gitObjects256 or ds.store.gitObjects256[oid].lifecycle != olcLive:
      setLastError("Missing or non-live object in Pack v2 export closure")
      return ROCAOS_ERR_NOT_FOUND
    if sha1:
      let short = narrowOid160(oid)
      let got = ds.getGitObject160(short, countTouch = false)
      if not got.ok:
        setLastError("Corrupt stored object in SHA-1 Pack v2 export")
        return ROCAOS_ERR_CORRUPTION
    else:
      let got = ds.getGitObject256(oid, countTouch = false)
      if not got.ok:
        setLastError("Corrupt stored object in SHA-256 Pack v2 export")
        return ROCAOS_ERR_CORRUPTION
    let grec = ds.store.gitObjects256[oid]
    case grec.kind
    of gokBlob:
      discard
    of gokTree:
      for te in grec.treeEntries:
        if te.mode == "160000":
          if te.childOid in ds.store.gitObjects256 and
             ds.store.gitObjects256[te.childOid].lifecycle == olcLive:
            stack.add(te.childOid)
        else:
          stack.add(te.childOid)
    of gokCommit:
      stack.add(grec.commitTreeOid)
      for p in grec.commitParents:
        if ds.store.followsParent(p):
          stack.add(p)
  ROCAOS_OK

proc rocaos_export_pack_v2*(storePtr: pointer,
                            sha1: int32,
                            root_oids_hex: ptr cstring,
                            root_count: csize_t,
                            out_pack_buf: ptr ptr uint8,
                            out_pack_len: ptr csize_t): int32 {.
                            exportc: "rocaos_export_pack_v2", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_pack_buf != nil: out_pack_buf[] = nil
  if out_pack_len != nil: out_pack_len[] = 0
  if storePtr == nil or not isLive(storePtr) or
     (sha1 != 0'i32 and sha1 != 1'i32) or
     root_oids_hex == nil or root_count == 0 or
     out_pack_buf == nil or out_pack_len == nil:
    setLastError("Invalid arguments to rocaos_export_pack_v2")
    return ROCAOS_ERR_INVALID_ARG
  if isPoisoned(storePtr):
    return ROCAOS_ERR_POISONED
  try:
    let ds = cast[RoCaosDiskStore](storePtr)
    if not ds.isOpen:
      setLastError("store is closed")
      return ROCAOS_ERR_INVALID_ARG
    let cArr = cast[ptr UncheckedArray[cstring]](root_oids_hex)
    var packBytes: seq[byte]
    if sha1 == 1'i32:
      var roots160 = newSeq[Digest160](int(root_count))
      var rootsWide = newSeq[Digest256](int(root_count))
      for i in 0 ..< int(root_count):
        if cArr[i] == nil or not parseHexDigest160($cArr[i], roots160[i]):
          setLastError("Invalid 40-hex SHA-1 root OID")
          return ROCAOS_ERR_INVALID_ARG
        rootsWide[i] = widenOid160(roots160[i])
      let vrc = verifyClosureForPackExport(ds, rootsWide, sha1 = true)
      if vrc != ROCAOS_OK:
        return vrc
      packBytes = ds.store.exportGitObjectsClosureAsPackV2Sha1(roots160)
    else:
      var roots256 = newSeq[Digest256](int(root_count))
      for i in 0 ..< int(root_count):
        if cArr[i] == nil or not parseHexDigest256($cArr[i], roots256[i]) or isSha1Key(roots256[i]):
          setLastError("Invalid 64-hex SHA-256 root OID")
          return ROCAOS_ERR_INVALID_ARG
      let vrc = verifyClosureForPackExport(ds, roots256, sha1 = false)
      if vrc != ROCAOS_OK:
        return vrc
      packBytes = ds.store.exportGitObjectsClosureAsPackV2(roots256)

    let buf = c_malloc(csize_t(max(1, packBytes.len)))
    if buf == nil:
      setLastError("malloc failed")
      return ROCAOS_ERR_IO
    if packBytes.len > 0:
      copyMem(buf, addr packBytes[0], packBytes.len)
    out_pack_buf[] = cast[ptr uint8](buf)
    out_pack_len[] = csize_t(packBytes.len)
    return ROCAOS_OK
  except RoCaosCorruptionError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_CORRUPTION
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_IO

proc rocaos_cell_encode_commit*(verb: uint8,
                                reader_acl: uint32,
                                payload: ptr uint8,
                                payload_len: csize_t,
                                ipv6: ptr uint8,
                                arg_path: ptr uint8,
                                route_flags: uint8,
                                prefer_arg_tree_inline: int32,
                                out_cells_buf: ptr char,
                                max_cells: csize_t,
                                out_cell_count: ptr csize_t): int32 {.
                                exportc: "rocaos_cell_encode_commit", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_cell_count != nil: out_cell_count[] = 0
  if verb > uint8(ord(high(UclVerb))) or reader_acl >= MaxReaderAcl or
     (payload == nil and payload_len > 0) or
     uint64(payload_len) > uint64(MaxSinglePacketPayloadBytes) or
     ipv6 == nil or arg_path == nil or route_flags >= 32'u8 or
     out_cells_buf == nil or out_cell_count == nil:
    setLastError("Invalid arguments to rocaos_cell_encode_commit")
    return ROCAOS_ERR_INVALID_ARG
  if UclVerb(verb) == uvDeltaPut and payload_len < 34:
    setLastError("uvDeltaPut requires 32-byte base OID + >= 2-byte Git delta")
    return ROCAOS_ERR_INVALID_ARG
  var path5: ArgTreeCoords5
  let pArr = cast[ptr UncheckedArray[uint8]](arg_path)
  for i in 0 ..< 5:
    if pArr[i] >= uint8(P83):
      setLastError("arg_path coordinate exceeds P=83")
      return ROCAOS_ERR_INVALID_ARG
    path5[i] = pArr[i]
  var ip16: OverlayIPv6
  let ipArr = cast[ptr UncheckedArray[uint8]](ipv6)
  for i in 0 ..< 16:
    ip16[i] = ipArr[i]
  try:
    var paySeq = newSeq[byte](int(payload_len))
    if payload_len > 0:
      copyMem(addr paySeq[0], payload, int(payload_len))
    let cells = encodeSinglePacketCommit(
      UclVerb(verb), reader_acl, paySeq, ip16, path5,
      preferArgTreeInline = (prefer_arg_tree_inline != 0'i32),
      routeFlags = route_flags
    )
    if csize_t(cells.len) > max_cells:
      setLastError("max_cells buffer too small for encoded commit")
      return ROCAOS_ERR_INVALID_ARG
    let dst = cast[ptr UncheckedArray[char]](out_cells_buf)
    for idx, cell in cells:
      let base = idx * CellBytes
      for j in 0 ..< CellBytes:
        dst[base + j] = cell[j]
    out_cell_count[] = csize_t(cells.len)
    return ROCAOS_OK
  except CatchableError as e:
    setLastError(e.msg)
    return ROCAOS_ERR_INVALID_ARG
  except Defect as e:
    setLastError(e.msg)
    return ROCAOS_ERR_INVALID_ARG

proc rocaos_cell_rehome_ipv6*(in_cell: ptr char,
                              new_ipv6: ptr uint8,
                              new_route_flags: uint8,
                              out_cell: ptr char): int32 {.
                              exportc: "rocaos_cell_rehome_ipv6", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if in_cell == nil or new_ipv6 == nil or out_cell == nil or new_route_flags >= 32'u8:
    setLastError("Invalid arguments to rocaos_cell_rehome_ipv6")
    return ROCAOS_ERR_INVALID_ARG
  var srcCell: RoCaosCell
  let srcArr = cast[ptr UncheckedArray[char]](in_cell)
  for i in 0 ..< CellBytes:
    if Decode83[ord(srcArr[i])] < 0:
      setLastError("Invalid non-F_83 character in rotary cell")
      return ROCAOS_ERR_CORRUPTION
    srcCell[i] = srcArr[i]
  if cellTheta0(srcCell) > ThetaHeadExternalRef:
    setLastError("rehome_ipv6 requires a Mode-0 Head cell (theta[0] in 0..19)")
    return ROCAOS_ERR_INVALID_ARG
  var ip16: OverlayIPv6
  let ipArr = cast[ptr UncheckedArray[uint8]](new_ipv6)
  for i in 0 ..< 16:
    ip16[i] = ipArr[i]
  let rotated = rehomeCellIpv6(srcCell, ip16, new_route_flags)
  let dstArr = cast[ptr UncheckedArray[char]](out_cell)
  for i in 0 ..< CellBytes:
    dstArr[i] = rotated[i]
  ROCAOS_OK

proc rocaos_cell_curry_path*(in_cell: ptr char,
                             mount_level: int32,
                             shift_offset: int32,
                             out_cell: ptr char): int32 {.
                             exportc: "rocaos_cell_curry_path", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if in_cell == nil or out_cell == nil or mount_level < 0'i32 or mount_level >= 5'i32:
    setLastError("Invalid arguments to rocaos_cell_curry_path")
    return ROCAOS_ERR_INVALID_ARG
  var srcCell: RoCaosCell
  let srcArr = cast[ptr UncheckedArray[char]](in_cell)
  for i in 0 ..< CellBytes:
    if Decode83[ord(srcArr[i])] < 0:
      setLastError("Invalid non-F_83 character in rotary cell")
      return ROCAOS_ERR_CORRUPTION
    srcCell[i] = srcArr[i]
  let t0 = cellTheta0(srcCell)
  if t0 > ThetaHeadExternalRef and t0 != ThetaArgTreeInline:
    setLastError("curry_path requires Mode-0 or Mode-50 cell")
    return ROCAOS_ERR_INVALID_ARG
  let curried = curryCellArgPath(srcCell, int(mount_level), int(shift_offset))
  let dstArr = cast[ptr UncheckedArray[char]](out_cell)
  for i in 0 ..< CellBytes:
    dstArr[i] = curried[i]
  ROCAOS_OK

proc rocaos_cell_unpack_single*(cells_buf: ptr char,
                                cell_count: csize_t,
                                out_verb: ptr uint8,
                                out_reader_acl: ptr uint32,
                                out_ipv6: ptr uint8,
                                out_arg_path: ptr uint8,
                                out_route_flags: ptr uint8,
                                out_payload_buf: ptr ptr uint8,
                                out_payload_len: ptr csize_t): int32 {.
                                exportc: "rocaos_cell_unpack_single", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if out_payload_buf != nil: out_payload_buf[] = nil
  if out_payload_len != nil: out_payload_len[] = 0
  if cells_buf == nil or cell_count == 0 or cell_count > csize_t(MaxCellsPerPacket) or
     out_payload_buf == nil or out_payload_len == nil:
    setLastError("Invalid arguments to rocaos_cell_unpack_single")
    return ROCAOS_ERR_INVALID_ARG
  let srcArr = cast[ptr UncheckedArray[char]](cells_buf)
  var cells = newSeq[RoCaosCell](int(cell_count))
  for idx in 0 ..< int(cell_count):
    let base = idx * CellBytes
    for j in 0 ..< CellBytes:
      cells[idx][j] = srcArr[base + j]
  let scan = scanAndUnpackCells(cells)
  if scan.corruptedCellIndices.len > 0 or scan.orphanDataCellIndices.len > 0 or
     scan.commits.len != 1 or not scan.commits[0].commitVerified or
     not scan.commits[0].hasPlainPayload:
    setLastError("Corrupted, truncated, or unverified rotary cell commit")
    return ROCAOS_ERR_CORRUPTION
  let cm = scan.commits[0]
  if out_verb != nil: out_verb[] = uint8(ord(cm.headInfo.verb))
  if out_reader_acl != nil: out_reader_acl[] = cm.headInfo.readerAcl
  if out_ipv6 != nil:
    let ipDst = cast[ptr UncheckedArray[uint8]](out_ipv6)
    for i in 0 ..< 16: ipDst[i] = cm.headInfo.ipv6[i]
  if out_arg_path != nil:
    let pDst = cast[ptr UncheckedArray[uint8]](out_arg_path)
    for i in 0 ..< 5: pDst[i] = cm.headInfo.argPath[i]
  if out_route_flags != nil: out_route_flags[] = cm.headInfo.routeFlags
  let buf = c_malloc(csize_t(max(1, cm.payload.len)))
  if buf == nil:
    setLastError("malloc failed")
    return ROCAOS_ERR_IO
  if cm.payload.len > 0:
    copyMem(buf, unsafeAddr cm.payload[0], cm.payload.len)
  out_payload_buf[] = cast[ptr uint8](buf)
  out_payload_len[] = csize_t(cm.payload.len)
  ROCAOS_OK

when defined(rocaosFaultInjection):
  proc rocaos_test_inject_fault*(storePtr: pointer, point: int32): int32 {.
      exportc: "rocaos_test_inject_fault", cdecl, dynlib.} =
    ## Test builds only, not in `rocaos.h`: arms one `FaultPoint` of the next batch commit.
    onStore(storePtr, ds):
      if point < int32(ord(fpNone)) or point > int32(ord(high(FaultPoint))):
        ROCAOS_ERR_INVALID_ARG
      else:
        ds.injectFault = FaultPoint(point)
        if ds.injectFault == fpSnapshotWrite:
          ds.snapshotEveryWalFrames = 1 ## the C ABI has no setter for the periodic snapshot
        elif ds.injectFault == fpRidxSeal and ds.maxSegmentBytes > 64:
          ds.maxSegmentBytes = 64 ## force multi-object batch rollover so `ridxSealPending` runs
        ROCAOS_OK

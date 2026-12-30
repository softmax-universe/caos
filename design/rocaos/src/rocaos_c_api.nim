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
import ./[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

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

static:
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

proc rocaos_head_object_sha256*(storePtr: pointer,
                                hex64: cstring,
                                count_touch: int32): int32 {.exportc: "rocaos_head_object_sha256", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or hex64 == nil:
    setLastError("NULL or closed argument to rocaos_head_object_sha256")
    return ROCAOS_ERR_INVALID_ARG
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

proc rocaos_get_recovery_info*(storePtr: pointer,
                               out_info: ptr CRocaosRecoveryInfo): int32 {.exportc: "rocaos_get_recovery_info", cdecl, dynlib.} =
  rocaosEnsureNimInit()
  clearLastError()
  if storePtr == nil or not isLive(storePtr) or out_info == nil:
    setLastError("NULL or closed argument to rocaos_get_recovery_info")
    return ROCAOS_ERR_INVALID_ARG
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

proc parseReaderOid(hex: cstring, sha1: bool, oid: var Digest256): bool =
  if sha1:
    var short: Digest160
    if not parseHexDigest160($hex, short):
      return false
    oid = widenOid160(short)
    return true
  parseHexDigest256($hex, oid)

proc readerHead(readerPtr: pointer, hex: cstring, sha1: bool): int32 =
  if readerPtr == nil or hex == nil:
    return readerFail(readerPtr, ROCAOS_ERR_INVALID_ARG, "NULL reader argument")
  readerClear(readerPtr)
  try:
    var oid: Digest256
    if not parseReaderOid(hex, sha1, oid):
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
    if not parseReaderOid(hex, sha1, oid):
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

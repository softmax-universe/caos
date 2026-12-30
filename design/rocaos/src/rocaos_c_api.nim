## Zero-Dependency Static C ABI / Rust FFI Entrypoint for `RoCAOS` (`librocaos.a` + `include/rocaos.h`).
##
## Compile into a standalone static archive with:
##   nim c --app:staticLib --noMain --mm:orc --threads:off -d:release \
##     --nimcache:/tmp/nimcache_rocaos_ffi -o:/tmp/librocaos.a src/rocaos_c_api.nim
##
## The same source builds `librocaos.so` with `--app:lib`; only the `rocaos_*` symbols are public.
##
## Thread-safety note: `rocaos_store_t*` is single-writer (`--threads:off`) and must be
## synchronized externally (e.g. `Mutex<RoCaosHandle>` in Rust `caosd`).

import std/[sets, tables]
import ./[rocaos_crypto, rocaos_store, rocaos_disk]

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
void NimMain(void);
static int g_rocaos_nim_initialized = 0;
static void rocaos_ensure_nim_init(void) {
    if (!g_rocaos_nim_initialized) {
        g_rocaos_nim_initialized = 1;
        NimMain();
    }
}
""".}

proc rocaosEnsureNimInit() {.importc: "rocaos_ensure_nim_init", nodecl.}

var gLastErrorBuf: array[512, char]
var gLiveHandles: HashSet[pointer]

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
  if storePtr == nil or storePtr notin gLiveHandles:
    setLastError("NULL or already-closed store handle")
    return ROCAOS_ERR_INVALID_ARG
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles or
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
  if storePtr == nil or storePtr notin gLiveHandles or hex64 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or hex64 == nil or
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil or target_hex64 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil or out_hex64 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or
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
  if storePtr == nil or storePtr notin gLiveHandles or hex40 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or hex40 == nil or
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil or target_hex40 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or ref_name == nil or out_hex40 == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles:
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
  if storePtr == nil or storePtr notin gLiveHandles or out_info == nil:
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
  if storePtr == nil or storePtr notin gLiveHandles or out_hex == nil or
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

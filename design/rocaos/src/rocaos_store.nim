## RoCAOS 4 KiB-Aligned `EpochBand` Cell Store + CAOS-Owned Standard Git Pack-Delta Slab,
## Canonical-`c` Deduplication, Handle-Pinned Merge Reducers, Two-Gear `Liquid -> Sealed`
## Checkpointing, Two-Stage Tombstone/Revival GC, and Native Git `tree` / `.pack` v2 Export.
##
## Replaces custom chunking with Git's battle-tested `gitformat-pack(5)` rolling-window delta
## format (`OBJ_BLOB` + `OBJ_OFS_DELTA` / `OBJ_REF_DELTA`) under CAOS's own immutable append-only
## slab and two-stage grace-window GC rules (never running `git gc` or rewriting live packs).

import std/[algorithm, deques, sets, strutils, tables]
import ./rocaos_crypto
import ./rocaos_cell
import ./rocaos_git_delta
import ./rocaos_iblt
export rocaos_iblt

const
  PageBytes* = 4096
  CellsPerPage* = PageBytes div CellBytes ## Exactly 64 cells = 1 NVMe / Linux 4 KiB page!
  MaxGitDeltaChainDepth* = 16             ## Bounded delta-chain depth so warm reads stay fast
  MaxCheckpointPathDepth* = 256           ## Path components a tree-free checkpoint accepts
  MaxMountDepth* = 64                     ## Bounded nested sub-handle mount depth
  MaxWorkspaceIdBytes* = 4096
  GitModeRegularFile* = 0o100644'u32
  GitModeTreeDir* = 0o040000'u32

type
  RoCaosPage* = array[CellsPerPage, RoCaosCell]

  MergeReducerKind* = enum
    mrAppendLog = 0'u8
    mrLwwRegister = 1'u8
    mrArgTreeCurry = 2'u8
    mrStrict3Way = 3'u8

  ObjectLifecycle* = enum
    olcLive
    olcTombstoned
    olcReclaimed

  GitObjectKind* = enum
    gokBlob   = 0'u8
    gokTree   = 1'u8
    gokCommit = 2'u8

  GitObjectStatus* = enum
    gosMissing               = 0'u8
    gosLive                  = 1'u8
    gosTombstonedRecoverable = 2'u8
    gosReclaimed             = 3'u8

  GitTreeEntry* = object
    mode*: string
    name*: string
    childOid*: Digest256

  GitObject256Record* = object
    oid256*: Digest256
    kind*: GitObjectKind
    lifecycle*: ObjectLifecycle
    createdEpoch*: int
    tombstonedEpoch*: int
    lastTouchedEpoch*: int
    uncompressedLen*: int
    backedByPackBlobs*: bool
    isTreeRecipe*: bool ## Canonical tree body is derived from immutable `treeEntries`, not a slab.
    recipeBase*: Digest256
      ## Recipe of the previous step of the same directory (zero = none). Only a hint for
      ## delta-encoding the persisted forms; nothing depends on it staying retained.
    hasDiskLoc*: bool
    diskSegId*: uint32
    diskRecOffset*: uint64
    contentLoaded*: bool
    rawContent*: seq[byte]
    treeEntries*: seq[GitTreeEntry]
    commitTreeOid*: Digest256
    commitParents*: seq[Digest256]

  PackPayloadLoader* = proc(segId: uint32, offset: uint64, expectedOid: Digest256,
                            wantDelta: bool, outKind: var uint8, outBytes: var seq[byte]): bool {.closure.}
  CellSpanLoader* = proc(startIdx: uint64, count: uint16,
                         outCells: var seq[RoCaosCell]): bool {.closure.}

  CanonicalObjectRecord* = object
    c*: CanonicalC32
    lifecycle*: ObjectLifecycle
    refCount*: int
    createdEpoch*: int
    tombstonedEpoch*: int
    hasDiskCellSpan*: bool
    diskCellStartIdx*: uint64
    diskCellCount*: uint16
    cellsLoaded*: bool
    rawCells*: seq[RoCaosCell]
    invariantBytes*: seq[byte]
    invariantDigest*: Digest256

  PackStorageKind* = enum
    pskFullBaseBlob
    pskGitDelta

  PackBlobRecord* = object
    gitBlobOid*: Digest256
    lifecycle*: ObjectLifecycle
    refCount*: int
    createdEpoch*: int
    tombstonedEpoch*: int
    lastTouchedEpoch*: int
    chainDepth*: int
    uncompressedLen*: int
    storedInCellSlabs*: bool ## True when bytes already live inside 64B cell pages (`<= 864 B` or inline `uvDeltaPut`)
    carrierCells*: seq[CanonicalC32] ## Backing cell-slab records when `storedInCellSlabs == true`
    packSlabEntryBytes*: int ## Non-zero only for external pack-slab records (`> 864 B` base or `> 832 B` delta)
    hasDiskLoc*: bool
    diskSegId*: uint32
    diskRecOffset*: uint64
    payloadLoaded*: bool
    case kind*: PackStorageKind
    of pskFullBaseBlob:
      rawBlob*: seq[byte]
    of pskGitDelta:
      baseBlobOid*: Digest256
      deltaBytes*: seq[byte]
      hasPinnedBaseCell*: bool
      pinnedBaseCellC*: CanonicalC32

  EpochPageSlab* = object
    epoch*: int
    pages*: seq[RoCaosPage]
    usedInLastPage*: int
    totalCellsAppended*: int

  PendingKeyDiff* = object
    hadAtLastSeal*: bool
    digestAtLastSeal*: Digest256
    hasNow*: bool
    digestNow*: Digest256

  HandleEntry* = object
    path*: string
    argCoords*: ArgTreeCoords5
    cell*: RoCaosCell
    canonical*: CanonicalC32
    hasGitBlob*: bool
    gitBlobOid*: Digest256
    payloadDigest*: Digest256
    hlcTick*: uint64

  RoCaosHandle* = ref object
    handleId*: string
    coreKey*: Digest256 ## Stable local core identity (never invalidated by seal()!)
    pinnedReducer*: MergeReducerKind
    ownerAcl*: uint32
    ringKind*: RingModulusKind
    liquidRing*: LiquidRing16
    solidRing*: SolidSisRing1024
    logSl2*: Sl2Matrix64
    entries*: Table[string, HandleEntry]
    nextLogSeq*: uint64
    flatArgCells*: seq[RoCaosCell]
    headCommitC*: CanonicalC32
    hasHeadCommit*: bool
    pendingDiffs*: Table[string, PendingKeyDiff]
    liquidOpsSinceSeal*: int
    solidDiffsExpandedTotal*: int
    sealCells*: seq[RoCaosCell]
    conflictCells*: seq[RoCaosCell]

  RoCaosStoreStats* = object
    packetsIngested*: int
    wirePayloadBytesIngested*: int
    cellsAppendedToSlabs*: int
    pagesAllocated*: int
    packSlabEntriesAppended*: int
    packSlabBytesAppended*: int   ## Live + historical bytes appended to CAOS Git-pack-delta slab
    packSlabLiveBytes*: int       ## Currently non-reclaimed bytes in CAOS Git-pack-delta slab
    singlePacketGitDeltasApplied*: int
    packSlabGitDeltasApplied*: int
    uniqueCanonicalObjects*: int
    canonicalDedupHits*: int
    interiorGitTreesCreated*: int ## Always 0 inside RoCAOS hot path!
    reducerHijacksRejected*: int
    corruptedCellsIsolated*: int
    sealsEmitted*: int
    conflictsEmitted*: int
    tombstonedObjects*: int
    revivedObjects*: int
    reclaimedObjects*: int

  LtWorkspaceLeafVal* = tuple[mode: string, oid: Digest256]
  LtWorkspaceMountVal* = tuple[childStepId: Digest256, childHintId: string]

  LtWorkspaceState* = ref object
    sha1Namespace*: bool
    frozen*: bool
    leaves*: Table[string, LtWorkspaceLeafVal]
    mounts*: Table[string, LtWorkspaceMountVal]
    dirChildCounts*: Table[string, int]
    ltHash*: LtHash1024
    cachedStepId*: Digest256
    stepIdValid*: bool
    cachedPrefix128*: RatelessPrefix128
      ## Rateless IBLT buckets `0 ..< 128` over `leaves` and `mounts`; meaningful only while
      ## `prefixCacheValid`. Built by the first `encodeWorkspaceRatelessIblt`, never persisted.
    prefixCacheValid*: bool
      ## Every mutation of `leaves` / `mounts` must update the cache or clear this flag.

  LtWorkspace* = ref object
    workspaceId*: string
    state*: LtWorkspaceState

  WorkspaceOpStatus* = enum
    wosOk
    wosInvalidArg
    wosNotFound
    wosClosure
    wosConflict
    wosCorruption

  WorkspaceBatchDelta* = object
    cloneFromWorkspaceId*: string ## Non-empty for 3-way merge (`cloneFrom -> dst`); empty for in-place delta
    delMounts*: seq[string]
    delLeaves*: seq[string]
    putLeaves*: seq[tuple[path, mode: string, oid: Digest256]]
    putMounts*: seq[tuple[prefix: string, childStepId: Digest256, childHintId: string]]
    expectedFinalStepId*: Digest256

  ColdSource*[V] = ref object
    ## Entries that are not in memory as records (the writer's sealed-segment `.ridx` tier).
    ## A key is never both here and in the hot table.
    count*: proc(): int {.closure.}
    has*: proc(key: Digest256): bool {.closure.}
    get*: proc(key: Digest256): V {.closure.} ## Only for keys that `has`
    peek*: proc(key: Digest256): V {.closure.}
      ## `get` without what has to be read from a slab (tree and commit edges)
    same*: proc(key: Digest256, val: V): bool {.closure.}
      ## `val` is exactly what `get` returns, so storing it changes nothing
    drop*: proc(key: Digest256) {.closure.}
    addKeys*: proc(dst: var seq[Digest256]) {.closure.}

  TierTable*[V] = object
    ## The `Table` operations the store needs, over a hot table and an optional cold source.
    ## Reads return copies; change a record through `[]=` or `edit`.
    hot*: Table[Digest256, V]
    cold*: ColdSource[V]

  RoCaosStore* = ref object
    currentEpoch*: int
    graceEpochs*: int
    ringKind*: RingModulusKind
    commitHorizonDepth*: int
      ## `0` = unlimited history. `>= 1`: GC keeps at most this many parent edges behind each
      ## `refs/heads/*` / `refs/cogora/*` tip (`docs/HORIZON_COMMIT_GC.md`).
    historyShallow*: bool
      ## A horizon was set at some time: a commit's parent may be gone (a shallow boundary).
    objects*: Table[CanonicalC32, CanonicalObjectRecord]
    packBlobs*: TierTable[PackBlobRecord]
    gitObjects256*: TierTable[GitObject256Record]
    gitRefs256*: Table[string, Digest256]
    handles*: Table[string, RoCaosHandle]
    workspaces*: Table[string, LtWorkspace]
    pinnedMountSnapshots*: Table[Digest256, LtWorkspaceState]
    ghostBases*: HashSet[Digest256]
      ## Reclaimed ids whose slab record is kept because other records delta against it.
    slabs*: seq[EpochPageSlab]
    stats*: RoCaosStoreStats
    packPayloadLoader*: PackPayloadLoader
    cellSpanLoader*: CellSpanLoader

  ApplyResult* = object
    ok*: bool
    conflictEmitted*: bool
    dedupHit*: bool
    usedGitDelta*: bool
    wireCells*: seq[RoCaosCell]
    appliedCell*: RoCaosCell
    conflictCell*: RoCaosCell
    err*: string

  MaterializedGitExport* = object
    rootTreeDigest*: Digest256
    treeObjects*: Table[Digest256, seq[byte]]
    blobObjects*: Table[Digest256, seq[byte]]

static:
  doAssert sizeof(RoCaosPage) == 4096

# ---------------------------------------------------------------------------
# SHA-1 object ids share the 32-byte key space with SHA-256: 20 id bytes followed by a fixed
# 12-byte marker. A SHA-256 digest ending in the marker needs ~2^96 work, and the SHA-256 APIs
# and parsers refuse such ids, so the two namespaces cannot reference each other.
# ---------------------------------------------------------------------------

const
  Sha1KeyMarker: array[12, byte] = [
    0'u8, byte('R'), byte('o'), byte('C'), byte('A'), byte('O'), byte('S'),
    byte('-'), byte('S'), byte('H'), byte('A'), byte('1')]
  Sha1RefPrefix* = "\0sha1:" ## SHA-1 refs live in `gitRefs256` under this prefix (C strings hold no NUL)

# ---------------------------------------------------------------------------
# Two-tier object tables
# ---------------------------------------------------------------------------

proc initTierTable*[V](cap: int = 32): TierTable[V] =
  result.hot = initTable[Digest256, V](cap)

proc inCold[V](t: TierTable[V], key: Digest256): bool {.inline.} =
  t.cold != nil and t.cold.has(key)

proc contains*[V](t: TierTable[V], key: Digest256): bool =
  key in t.hot or t.inCold(key)

proc hasKey*[V](t: TierTable[V], key: Digest256): bool = key in t

proc len*[V](t: TierTable[V]): int =
  result = t.hot.len
  if t.cold != nil: result += t.cold.count()

proc `[]`*[V](t: TierTable[V], key: Digest256): V =
  if key in t.hot:
    return t.hot[key]
  if t.inCold(key):
    return t.cold.get(key)
  raise newException(KeyError, "key not found in object table")

proc getOrDefault*[V](t: TierTable[V], key: Digest256): V =
  if key in t.hot:
    return t.hot[key]
  if t.inCold(key):
    return t.cold.get(key)

proc peek*[V](t: TierTable[V], key: Digest256): V =
  ## For lifecycle and kind probes: edges of a cold tree or commit may be left out.
  if key in t.hot:
    return t.hot[key]
  if t.inCold(key):
    return t.cold.peek(key)
  raise newException(KeyError, "key not found in object table")

proc `[]=`*[V](t: var TierTable[V], key: Digest256, val: sink V) =
  if key notin t.hot and t.inCold(key):
    if t.cold.same(key, val): return
    t.cold.drop(key)
  t.hot[key] = val

proc edit*[V](t: var TierTable[V], key: Digest256): var V =
  ## The record in the hot table, moved there first if it is cold.
  if key notin t.hot and t.inCold(key):
    let val = t.cold.get(key)
    t.cold.drop(key)
    t.hot[key] = val
  t.hot[key]

proc del*[V](t: var TierTable[V], key: Digest256) =
  if key in t.hot: t.hot.del(key)
  elif t.inCold(key): t.cold.drop(key)

proc keySeq*[V](t: TierTable[V]): seq[Digest256] =
  result = newSeqOfCap[Digest256](t.len)
  for k in t.hot.keys: result.add(k)
  if t.cold != nil: t.cold.addKeys(result)

# The iterators walk a copy of the keys, so the loop body may move records between the tiers.
iterator keys*[V](t: TierTable[V]): Digest256 =
  for k in t.keySeq: yield k

iterator pairs*[V](t: TierTable[V]): (Digest256, V) =
  for k in t.keySeq:
    if k in t: yield (k, t[k])

iterator values*[V](t: TierTable[V]): V =
  for k in t.keySeq:
    if k in t: yield t[k]

template withValue*[V](t: TierTable[V], key: Digest256, val, body: untyped) =
  ## Read access: writing through `val` is lost for a cold key.
  let k = key
  if k in t:
    var copied = t[k]
    let val {.inject.} = addr copied
    body

template withValue*[V](t: TierTable[V], key: Digest256, val, body, orElse: untyped) =
  let k = key
  if k in t:
    var copied = t[k]
    let val {.inject.} = addr copied
    body
  else:
    orElse

func widenOid160*(oid: Digest160): Digest256 =
  for i in 0 ..< 20: result[i] = oid[i]
  for i in 0 ..< 12: result[20 + i] = Sha1KeyMarker[i]

func isSha1Key*(key: Digest256): bool {.inline.} =
  for i in 0 ..< 12:
    if key[20 + i] != Sha1KeyMarker[i]:
      return false
  true

func narrowOid160*(key: Digest256): Digest160 =
  for i in 0 ..< 20: result[i] = key[i]

func oidHex*(key: Digest256): string =
  if isSha1Key(key): digest160ToHex(narrowOid160(key)) else: digestToHex(key)

func gitKindString*(kind: GitObjectKind): string {.inline.} =
  case kind
  of gokBlob: "blob"
  of gokTree: "tree"
  of gokCommit: "commit"

func gitObjectDigest*(kindTag: string, body: openArray[byte]): tuple[digest: Digest256, rawObj: seq[byte]] =
  ## Canonical SHA-256 Git object framing: `"<kindTag> <len>\0" || body`.
  let hdr = kindTag & " " & $body.len & "\x00"
  var raw = newSeq[byte](hdr.len + body.len)
  for i in 0 ..< hdr.len: raw[i] = byte(ord(hdr[i]))
  for i in 0 ..< body.len: raw[hdr.len + i] = body[i]
  (sha256Digest(raw), raw)

func gitObjectKey*(kindTag: string, body: openArray[byte],
                   sha1: bool): tuple[digest: Digest256, rawObj: seq[byte]] =
  ## Store key of a Git object in the chosen namespace, plus its framed bytes.
  if not sha1:
    return gitObjectDigest(kindTag, body)
  let hdr = kindTag & " " & $body.len & "\x00"
  var raw = newSeq[byte](hdr.len + body.len)
  for i in 0 ..< hdr.len: raw[i] = byte(ord(hdr[i]))
  for i in 0 ..< body.len: raw[hdr.len + i] = body[i]
  (widenOid160(sha1Digest(raw)), raw)

func gitBlobDigestOnly*(body: openArray[byte]): Digest256 =
  let hdr = "blob " & $body.len & "\x00"
  var raw = newSeq[byte](hdr.len + body.len)
  for i in 0 ..< hdr.len: raw[i] = byte(ord(hdr[i]))
  for i in 0 ..< body.len: raw[hdr.len + i] = body[i]
  sha256Digest(raw)

func newRoCaosStore*(graceEpochs: int = 2,
                     ringKind: RingModulusKind = rmkCunningham65521): RoCaosStore =
  new(result)
  result.currentEpoch = 0
  result.graceEpochs = max(1, graceEpochs)
  result.ringKind = ringKind
  result.objects = initTable[CanonicalC32, CanonicalObjectRecord]()
  result.packBlobs = initTierTable[PackBlobRecord]()
  result.gitObjects256 = initTierTable[GitObject256Record]()
  result.gitRefs256 = initTable[string, Digest256]()
  result.handles = initTable[string, RoCaosHandle]()
  result.workspaces = initTable[string, LtWorkspace]()
  result.pinnedMountSnapshots = initTable[Digest256, LtWorkspaceState]()
  result.slabs = @[EpochPageSlab(epoch: 0, pages: @[], usedInLastPage: CellsPerPage, totalCellsAppended: 0)]

proc appendCellsToSlab*(store: RoCaosStore, cells: openArray[RoCaosCell]) =
  ## Appends `64-byte` cells directly into `4,096-byte` (`64`-cell) pages with zero page-crossing tears.
  var slabIdx = store.slabs.high
  for cell in cells:
    if store.slabs[slabIdx].usedInLastPage == CellsPerPage:
      var blankPage: RoCaosPage
      store.slabs[slabIdx].pages.add(blankPage)
      store.slabs[slabIdx].usedInLastPage = 0
      inc store.stats.pagesAllocated
    let pIdx = store.slabs[slabIdx].pages.high
    let slot = store.slabs[slabIdx].usedInLastPage
    store.slabs[slabIdx].pages[pIdx][slot] = cell
    inc store.slabs[slabIdx].usedInLastPage
    inc store.slabs[slabIdx].totalCellsAppended
    inc store.stats.cellsAppendedToSlabs

proc advanceEpoch*(store: RoCaosStore) =
  inc store.currentEpoch
  store.slabs.add(EpochPageSlab(
    epoch: store.currentEpoch,
    pages: @[],
    usedInLastPage: CellsPerPage,
    totalCellsAppended: 0
  ))

proc registerHandle*(store: RoCaosStore, handleId: string,
                     pinnedReducer: MergeReducerKind,
                     ownerAcl: uint32): RoCaosHandle =
  doAssert handleId notin store.handles, "Handle already registered: " & handleId
  new(result)
  result.handleId = handleId
  result.coreKey = sha256String("rocaos:handle:core:v1:" & handleId)
  result.pinnedReducer = pinnedReducer
  result.ownerAcl = ownerAcl
  result.ringKind = store.ringKind
  result.liquidRing = initLiquidRing16(store.ringKind)
  result.solidRing = initSolidSisRing1024(store.ringKind)
  result.logSl2 = sl2Identity()
  result.entries = initTable[string, HandleEntry]()
  result.pendingDiffs = initTable[string, PendingKeyDiff]()
  store.handles[handleId] = result

proc cellAsBytes(cell: RoCaosCell): seq[byte] =
  result = newSeq[byte](CellBytes)
  for i in 0 ..< CellBytes:
    result[i] = byte(ord(cell[i]))

# ---------------------------------------------------------------------------
# 1. Canonical-`c` Cell Object Index & CAOS Git Pack-Delta Blob Table
# ---------------------------------------------------------------------------

proc ensureCanonicalCellsLoaded*(store: RoCaosStore, c: CanonicalC32): bool =
  if c notin store.objects:
    return false
  var rec = store.objects[c]
  if rec.lifecycle == olcReclaimed:
    return false
  if rec.cellsLoaded and rec.rawCells.len > 0:
    return true
  if rec.hasDiskCellSpan and store.cellSpanLoader != nil:
    var loaded: seq[RoCaosCell]
    if not store.cellSpanLoader(rec.diskCellStartIdx, rec.diskCellCount, loaded):
      return false
    if loaded.len == 0:
      return false
    rec.rawCells = loaded
    let scan = scanAndUnpackCells(loaded)
    if scan.commits.len == 1:
      let cm = scan.commits[0]
      if cm.headInfo.kind == ckProtectedInline:
        rec.invariantBytes = cellAsBytes(loaded[0])
      elif not (cm.headInfo.kind == ckHeadPointer and cm.headInfo.theta[0] == ThetaHeadExternalRef):
        rec.invariantBytes = cm.payload
    rec.cellsLoaded = true
    store.objects[c] = rec
    return true
  false

proc resolveGitBlobBytes*(store: RoCaosStore, blobOid: Digest256, outBytes: var seq[byte]): bool
proc gitObjectBody*(store: RoCaosStore, oid256: Digest256, body: var seq[byte]): bool
proc ensureGitObjectContentLoaded*(store: RoCaosStore, oid256: Digest256): bool

proc ensurePackBlobLoaded*(store: RoCaosStore, blobOid: Digest256): bool =
  if blobOid notin store.packBlobs:
    return false
  if blobOid notin store.packBlobs.hot: ## cold: verify the record, cache nothing
    var rpkKind: uint8
    var loadedBytes: seq[byte]
    let cold = store.packBlobs[blobOid]
    return store.packPayloadLoader != nil and
      store.packPayloadLoader(cold.diskSegId, cold.diskRecOffset, blobOid, false,
                              rpkKind, loadedBytes)
  var rec = store.packBlobs[blobOid]
  if rec.lifecycle == olcReclaimed:
    return false
  if rec.payloadLoaded:
    return true
  if rec.hasDiskLoc and store.packPayloadLoader != nil:
    var rpkKind: uint8
    var loadedBytes: seq[byte]
    if not store.packPayloadLoader(rec.diskSegId, rec.diskRecOffset, blobOid,
                                   rec.kind == pskGitDelta, rpkKind, loadedBytes):
      return false
    case rec.kind
    of pskFullBaseBlob:
      rec.rawBlob = loadedBytes
    of pskGitDelta:
      if rpkKind == 1'u8: ## stored `REF_DELTA` bytecode
        rec.deltaBytes = loadedBytes
      else:
        # The slab holds the full content (written by `/object`); rebuild the logical delta.
        var baseBytes: seq[byte]
        if not store.resolveGitBlobBytes(rec.baseBlobOid, baseBytes): return false
        rec.deltaBytes = createGitDelta(baseBytes, loadedBytes)
    rec.payloadLoaded = true
    store.packBlobs[blobOid] = rec
    return true
  if rec.storedInCellSlabs:
    for cc in rec.carrierCells:
      if store.ensureCanonicalCellsLoaded(cc):
        let orec = store.objects[cc]
        let scan = scanAndUnpackCells(orec.rawCells)
        if scan.commits.len == 1 and scan.commits[0].commitVerified:
          let cm = scan.commits[0]
          case rec.kind
          of pskFullBaseBlob:
            rec.rawBlob = cm.payload
            rec.payloadLoaded = true
            store.packBlobs[blobOid] = rec
            return true
          of pskGitDelta:
            var dBase: Digest256
            var dBytes: seq[byte]
            if decodeGitRefDeltaPayload(cm.payload, dBase, dBytes) and dBase == rec.baseBlobOid:
              rec.deltaBytes = dBytes
              rec.payloadLoaded = true
              store.packBlobs[blobOid] = rec
              return true
  false

proc syncBlobToGitObjects256*(store: RoCaosStore, blobOid: Digest256, uncompressedLen: int) =
  if blobOid in store.gitObjects256:
    var grec = store.gitObjects256[blobOid]
    if grec.lifecycle == olcReclaimed:
      # A new life of this id: the record it had before may since have been dropped and its
      # segment unlinked. The new one (if any) is bound by `setPackBlobDiskLoc`.
      grec.createdEpoch = store.currentEpoch
      grec.hasDiskLoc = false
      grec.diskSegId = 0
      grec.diskRecOffset = 0
    grec.kind = gokBlob
    grec.lifecycle = olcLive
    grec.tombstonedEpoch = -1
    if store.currentEpoch > grec.lastTouchedEpoch:
      grec.lastTouchedEpoch = store.currentEpoch
    grec.uncompressedLen = uncompressedLen
    grec.backedByPackBlobs = true
    store.gitObjects256[blobOid] = grec
  else:
    store.gitObjects256[blobOid] = GitObject256Record(
      oid256: blobOid,
      kind: gokBlob,
      lifecycle: olcLive,
      createdEpoch: store.currentEpoch,
      tombstonedEpoch: -1,
      lastTouchedEpoch: store.currentEpoch,
      uncompressedLen: uncompressedLen,
      backedByPackBlobs: true,
      contentLoaded: true
    )

proc retainCanonicalObject(store: RoCaosStore, c: CanonicalC32,
                           rawCells: seq[RoCaosCell],
                           invariantBytes: seq[byte]): tuple[dedupHit: bool, digest: Digest256] =
  let d = sha256Digest(invariantBytes)
  if c in store.objects:
    var rec = store.objects[c]
    if rec.lifecycle == olcReclaimed:
      rec.lifecycle = olcLive
      rec.refCount = 1
      rec.createdEpoch = store.currentEpoch
      rec.tombstonedEpoch = -1
      rec.cellsLoaded = true
      rec.rawCells = rawCells
      rec.invariantBytes = invariantBytes
      rec.invariantDigest = d
      store.objects[c] = rec
      store.appendCellsToSlab(rawCells)
      return (false, d)
    doAssert rec.invariantDigest == d, "Canonical-c collision or invariant mismatch detected!"
    if not rec.cellsLoaded:
      rec.rawCells = rawCells
      rec.invariantBytes = invariantBytes
      rec.cellsLoaded = true
    if rec.lifecycle == olcTombstoned:
      rec.lifecycle = olcLive
      dec store.stats.tombstonedObjects
      inc store.stats.revivedObjects
    inc rec.refCount
    store.objects[c] = rec
    inc store.stats.canonicalDedupHits
    return (true, rec.invariantDigest)
  else:
    store.objects[c] = CanonicalObjectRecord(
      c: c,
      lifecycle: olcLive,
      refCount: 1,
      createdEpoch: store.currentEpoch,
      tombstonedEpoch: -1,
      cellsLoaded: true,
      rawCells: rawCells,
      invariantBytes: invariantBytes,
      invariantDigest: d
    )
    inc store.stats.uniqueCanonicalObjects
    store.appendCellsToSlab(rawCells)
    return (false, d)

proc releaseCanonicalRef(store: RoCaosStore, c: CanonicalC32) =
  if c in store.objects:
    var rec = store.objects[c]
    if rec.refCount > 0:
      dec rec.refCount
    store.objects[c] = rec

proc resolveGitBlobBytes*(store: RoCaosStore, blobOid: Digest256, outBytes: var seq[byte]): bool =
  ## Reconstructs a blob by walking bounded `OBJ_REF_DELTA` / `OBJ_OFS_DELTA` chains (`<= 16` hops)
  ## in CAOS's unified `packBlobs` table (lazily `pread`ing snapshot-backed records when needed)
  ## and running Git's `patch-delta.c` `applyGitDelta`.
  if blobOid notin store.packBlobs:
    return false
  var chain: seq[Digest256]
  var cur = blobOid
  while true:
    if cur notin store.packBlobs:
      return false
    if cur notin store.packBlobs.hot: ## a cold blob is a full base
      let cold = store.packBlobs[cur]
      var rpkKind: uint8
      if store.packPayloadLoader == nil or
         not store.packPayloadLoader(cold.diskSegId, cold.diskRecOffset, cur, false,
                                     rpkKind, outBytes):
        return false
      chain.add(cur)
      break
    if not store.ensurePackBlobLoaded(cur):
      return false
    let rec = store.packBlobs[cur]
    if rec.lifecycle == olcReclaimed:
      return false
    chain.add(cur)
    if rec.kind == pskFullBaseBlob:
      outBytes = rec.rawBlob
      break
    if chain.len > MaxGitDeltaChainDepth:
      return false
    cur = rec.baseBlobOid

  for idx in countdown(chain.high - 1, 0):
    let drec = store.packBlobs[chain[idx]]
    var nextBuf: seq[byte]
    if not applyGitDelta(outBytes, drec.deltaBytes, nextBuf):
      return false
    outBytes = nextBuf
  if outBytes.len != store.packBlobs[blobOid].uncompressedLen:
    return false
  if (if isSha1Key(blobOid): gitObjectKey("blob", outBytes, true).digest
      else: gitBlobDigestOnly(outBytes)) != blobOid:
    return false
  true

proc retainExistingPackBlobRef(store: RoCaosStore, blobOid: Digest256) =
  doAssert blobOid in store.packBlobs
  var rec = store.packBlobs[blobOid]
  doAssert rec.lifecycle != olcReclaimed, "Cannot pin reclaimed base blob"
  if rec.lifecycle == olcTombstoned:
    rec.lifecycle = olcLive
    rec.tombstonedEpoch = -1
    dec store.stats.tombstonedObjects
    inc store.stats.revivedObjects
  rec.lastTouchedEpoch = max(rec.lastTouchedEpoch, store.currentEpoch)
  inc rec.refCount
  store.packBlobs[blobOid] = rec
  store.syncBlobToGitObjects256(blobOid, rec.uncompressedLen)

proc releasePackBlobRef(store: RoCaosStore, blobOid: Digest256) =
  if blobOid in store.packBlobs:
    var rec = store.packBlobs[blobOid]
    if rec.refCount > 0:
      dec rec.refCount
    store.packBlobs[blobOid] = rec

proc retainExistingCellPin(store: RoCaosStore, c: CanonicalC32) =
  doAssert c in store.objects
  var rec = store.objects[c]
  doAssert rec.lifecycle != olcReclaimed, "Cannot pin reclaimed backing cell record"
  if rec.lifecycle == olcTombstoned:
    rec.lifecycle = olcLive
    dec store.stats.tombstonedObjects
    inc store.stats.revivedObjects
  inc rec.refCount
  store.objects[c] = rec

proc packEntryFramingOverhead(uncompressedLen: int, isRefDelta: bool): int {.inline.} =
  ## Exact Pack v2 per-entry framing bytes: type+size varint + optional 32B `REF_DELTA` baseOid
  ## + RFC 1950 zlib stored-block framing (`2B` header + `5B * numBlocks` + `4B` Adler-32).
  var szBytes = 1
  var rem = uncompressedLen shr 4
  while rem > 0:
    inc szBytes
    rem = rem shr 7
  let numZlibBlocks = max(1, (uncompressedLen + 65534) div 65535)
  szBytes + (if isRefDelta: 32 else: 0) + (6 + 5 * numZlibBlocks)

proc promoteCellBlobToPackSlabIfNeeded(store: RoCaosStore, blobOid: Digest256, rec: var PackBlobRecord) =
  ## When an external-ref (`Mode 0 ExtRef`, `storedInCellSlabs == false`) commit deduplicates onto
  ## a blob previously backed only by inline cell pages (`rec.storedInCellSlabs == true`), promote
  ## the record into the pack-delta slab so `Mode 0 ExtRef` pointers never rely on an unpinned cell!
  if rec.storedInCellSlabs:
    if not rec.payloadLoaded:
      doAssert store.ensurePackBlobLoaded(blobOid), "Failed to load promoted cell blob"
      let loaded = store.packBlobs[blobOid]
      # Preserve the caller's revival/refcount/touch updates; the table still holds the old
      # lifecycle while the loader runs. Copy only the payload, not that stale record.
      case rec.kind
      of pskFullBaseBlob: rec.rawBlob = loaded.rawBlob
      of pskGitDelta: rec.deltaBytes = loaded.deltaBytes
      rec.payloadLoaded = true
    let pBytes =
      case rec.kind
      of pskFullBaseBlob:
        packEntryFramingOverhead(rec.rawBlob.len, isRefDelta = false) + rec.rawBlob.len
      of pskGitDelta:
        packEntryFramingOverhead(rec.deltaBytes.len, isRefDelta = true) + rec.deltaBytes.len
    rec.storedInCellSlabs = false
    rec.carrierCells = @[]
    rec.packSlabEntryBytes = pBytes
    inc store.stats.packSlabEntriesAppended
    store.stats.packSlabBytesAppended += pBytes
    store.stats.packSlabLiveBytes += pBytes

proc retainFullPackBlob(store: RoCaosStore, blobOid: Digest256,
                        rawBytes: seq[byte], storedInCellSlabs: bool,
                        carrierC: CanonicalC32 = default(CanonicalC32),
                        addRef: bool = true): bool =
  ## Returns `true` if `blobOid` hit an existing live/tombstoned record.
  let entryBytes =
    if storedInCellSlabs: 0
    else: packEntryFramingOverhead(rawBytes.len, isRefDelta = false) + rawBytes.len
  if blobOid in store.packBlobs:
    var rec = store.packBlobs[blobOid]
    if rec.lifecycle != olcReclaimed:
      if rec.lifecycle == olcTombstoned:
        rec.lifecycle = olcLive
        rec.tombstonedEpoch = -1
        dec store.stats.tombstonedObjects
        inc store.stats.revivedObjects
      rec.lastTouchedEpoch = max(rec.lastTouchedEpoch, store.currentEpoch)
      if not rec.payloadLoaded and rec.kind == pskFullBaseBlob and blobOid in store.packBlobs.hot:
        rec.rawBlob = rawBytes
        rec.payloadLoaded = true
      if storedInCellSlabs:
        if rec.storedInCellSlabs and carrierC notin rec.carrierCells:
          rec.carrierCells.add(carrierC)
      else:
        store.promoteCellBlobToPackSlabIfNeeded(blobOid, rec)
      if addRef:
        inc rec.refCount
      store.packBlobs[blobOid] = rec
      store.syncBlobToGitObjects256(blobOid, rec.uncompressedLen)
      return true
  store.packBlobs[blobOid] = PackBlobRecord(
    gitBlobOid: blobOid,
    lifecycle: olcLive,
    refCount: (if addRef: 1 else: 0),
    createdEpoch: store.currentEpoch,
    tombstonedEpoch: -1,
    lastTouchedEpoch: store.currentEpoch,
    chainDepth: 0,
    uncompressedLen: rawBytes.len,
    storedInCellSlabs: storedInCellSlabs,
    carrierCells: (if storedInCellSlabs: @[carrierC] else: @[]),
    packSlabEntryBytes: entryBytes,
    payloadLoaded: true,
    kind: pskFullBaseBlob,
    rawBlob: rawBytes
  )
  store.syncBlobToGitObjects256(blobOid, rawBytes.len)
  if entryBytes > 0:
    inc store.stats.packSlabEntriesAppended
    store.stats.packSlabBytesAppended += entryBytes
    store.stats.packSlabLiveBytes += entryBytes
  false

proc retainDeltaPackBlob(store: RoCaosStore, targetBlobOid, baseBlobOid: Digest256,
                         deltaBytes: seq[byte], uncompressedLen: int,
                         storedInCellSlabs: bool,
                         carrierC: CanonicalC32 = default(CanonicalC32)): bool =
  doAssert targetBlobOid != baseBlobOid, "Self-referential Git delta rejected"
  let entryBytes =
    if storedInCellSlabs: 0
    else: packEntryFramingOverhead(deltaBytes.len, isRefDelta = true) + deltaBytes.len
  if targetBlobOid in store.packBlobs:
    var rec = store.packBlobs[targetBlobOid]
    if rec.lifecycle != olcReclaimed:
      if rec.lifecycle == olcTombstoned:
        rec.lifecycle = olcLive
        rec.tombstonedEpoch = -1
        dec store.stats.tombstonedObjects
        inc store.stats.revivedObjects
      rec.lastTouchedEpoch = max(rec.lastTouchedEpoch, store.currentEpoch)
      if storedInCellSlabs:
        if rec.storedInCellSlabs and carrierC notin rec.carrierCells:
          rec.carrierCells.add(carrierC)
      else:
        store.promoteCellBlobToPackSlabIfNeeded(targetBlobOid, rec)
      inc rec.refCount
      store.packBlobs[targetBlobOid] = rec
      store.syncBlobToGitObjects256(targetBlobOid, rec.uncompressedLen)
      return true

  # Pin the base blob (AND its backing cell-slab carrier if `baseRec.storedInCellSlabs == true`)
  # until this delta record itself is Stage-2 reclaimed!
  store.retainExistingPackBlobRef(baseBlobOid)
  let baseRec = store.packBlobs[baseBlobOid]
  var pinCell = false
  var pinnedC: CanonicalC32
  if baseRec.storedInCellSlabs:
    for cc in baseRec.carrierCells:
      if cc in store.objects and store.objects[cc].lifecycle != olcReclaimed:
        store.retainExistingCellPin(cc)
        pinCell = true
        pinnedC = cc
        break
    doAssert pinCell, "storedInCellSlabs base blob lacks a non-reclaimed carrier cell record"

  store.packBlobs[targetBlobOid] = PackBlobRecord(
    gitBlobOid: targetBlobOid,
    lifecycle: olcLive,
    refCount: 1,
    createdEpoch: store.currentEpoch,
    tombstonedEpoch: -1,
    lastTouchedEpoch: store.currentEpoch,
    chainDepth: baseRec.chainDepth + 1,
    uncompressedLen: uncompressedLen,
    storedInCellSlabs: storedInCellSlabs,
    carrierCells: (if storedInCellSlabs: @[carrierC] else: @[]),
    packSlabEntryBytes: entryBytes,
    payloadLoaded: true,
    kind: pskGitDelta,
    baseBlobOid: baseBlobOid,
    deltaBytes: deltaBytes,
    hasPinnedBaseCell: pinCell,
    pinnedBaseCellC: pinnedC
  )
  store.syncBlobToGitObjects256(targetBlobOid, uncompressedLen)
  if entryBytes > 0:
    inc store.stats.packSlabEntriesAppended
    store.stats.packSlabBytesAppended += entryBytes
    store.stats.packSlabLiveBytes += entryBytes
  false

# ---------------------------------------------------------------------------
# 2. Handle Map Mutations, Reducers, Currying, Sealing & Two-Stage GC
# ---------------------------------------------------------------------------

proc recordHandleMapPut(store: RoCaosStore, h: RoCaosHandle,
                        path: string, argCoords: ArgTreeCoords5,
                        cell: RoCaosCell, c: CanonicalC32,
                        hasGitBlob: bool, gitBlobOid: Digest256,
                        payloadDigest: Digest256,
                        hlcTick: uint64) =
  if path in h.entries:
    let old = h.entries[path]
    h.liquidRing.removeEntry(path, old.payloadDigest)
    store.releaseCanonicalRef(old.canonical)
    if old.hasGitBlob:
      store.releasePackBlobRef(old.gitBlobOid)
    if path notin h.pendingDiffs:
      h.pendingDiffs[path] = PendingKeyDiff(
        hadAtLastSeal: true,
        digestAtLastSeal: old.payloadDigest,
        hasNow: true,
        digestNow: payloadDigest
      )
    else:
      var pd = h.pendingDiffs[path]
      pd.hasNow = true
      pd.digestNow = payloadDigest
      h.pendingDiffs[path] = pd
  else:
    if path notin h.pendingDiffs:
      h.pendingDiffs[path] = PendingKeyDiff(
        hadAtLastSeal: false,
        hasNow: true,
        digestNow: payloadDigest
      )
    else:
      var pd = h.pendingDiffs[path]
      pd.hasNow = true
      pd.digestNow = payloadDigest
      h.pendingDiffs[path] = pd

  h.liquidRing.addEntry(path, payloadDigest)
  inc h.liquidOpsSinceSeal
  h.entries[path] = HandleEntry(
    path: path,
    argCoords: argCoords,
    cell: cell,
    canonical: c,
    hasGitBlob: hasGitBlob,
    gitBlobOid: gitBlobOid,
    payloadDigest: payloadDigest,
    hlcTick: hlcTick
  )

proc rebuildFlatArgCells(h: RoCaosHandle) =
  var keys: seq[string]
  for k in h.entries.keys: keys.add(k)
  keys.sort()
  h.flatArgCells = newSeqOfCap[RoCaosCell](keys.len)
  for k in keys:
    h.flatArgCells.add(h.entries[k].cell)

proc emitStrict3WayConflictCell(store: RoCaosStore, h: RoCaosHandle,
                                incomingC: CanonicalC32, path: string): ApplyResult =
  var mat = newSeq[byte](64 + path.len)
  for i in 0 ..< 32: mat[i] = h.headCommitC[i]
  for i in 0 ..< 32: mat[32 + i] = incomingC[i]
  for i in 0 ..< path.len: mat[64 + i] = byte(ord(path[i]))
  var parentCheck16: array[16, byte]
  let ph = sha256Digest(incomingC)
  for i in 0 ..< 16: parentCheck16[i] = ph[i]

  let conflictCell = makeSealOrConflictCell(
    ThetaConflictException,
    reducerId = uint8(ord(h.pinnedReducer)),
    readerAcl = h.ownerAcl,
    sealMaterial = mat,
    auxCheck16 = parentCheck16,
    epochOrSyndrome = uint32(h.conflictCells.len + 1)
  )
  h.conflictCells.add(conflictCell)
  store.appendCellsToSlab([conflictCell])
  inc store.stats.conflictsEmitted
  ApplyResult(
    ok: false,
    conflictEmitted: true,
    conflictCell: conflictCell,
    err: "Concurrent 3-way edit conflict emitted as Mode 4 Exception Cell"
  )

proc applyCommitToHandle*(store: RoCaosStore, handleId: string,
                          commit: UnpackedCommit, path: string = "/",
                          hlcTick: uint64 = 0'u64,
                          claimedReducer: MergeReducerKind = mrAppendLog,
                          checkClaimedReducer: bool = false,
                          expectedParentC: CanonicalC32 = default(CanonicalC32),
                          hasExpectedParent: bool = false,
                          ingressSrcIpv6: OverlayIPv6 = default(OverlayIPv6),
                          sealIngressIpv6: bool = false): ApplyResult =
  ## Applies a cryptographically verified single-packet RoCAOS commit (including `uvDeltaPut`
  ## single-packet standard Git `OBJ_REF_DELTA` edits to arbitrarily large files!) to `handleId`.
  if handleId notin store.handles:
    return ApplyResult(ok: false, err: "Unknown handle: " & handleId)
  let h = store.handles[handleId]

  if checkClaimedReducer and claimedReducer != h.pinnedReducer:
    inc store.stats.reducerHijacksRejected
    return ApplyResult(ok: false, err: "Reducer hijack rejected: handle pins " & $h.pinnedReducer)

  if commit.headInfo.kind in {ckSisSeal, ckMergeConflict}:
    if commit.headInfo.reducerId != uint8(ord(h.pinnedReducer)):
      inc store.stats.reducerHijacksRejected
      return ApplyResult(ok: false, err: "Mode 4 cell reducerId mismatch against pinned handle reducer")

  if not commit.commitVerified:
    return ApplyResult(ok: false, err: "Detached external/seal cell requires verified target or seal material")

  if h.pinnedReducer == mrArgTreeCurry and commit.headInfo.kind notin {ckHeadPointer, ckArgTreeInline}:
    return ApplyResult(ok: false, err: "mrArgTreeCurry requires rotatable Mode 0 or Mode 50 cells")

  var isGitRefDelta = false
  var deltaBaseOid: Digest256
  var gitDeltaBytes: seq[byte]
  var resolvedPayload: seq[byte]
  var targetGitBlobOid: Digest256
  var hasGitBlob = false

  if commit.headInfo.verb == uvDeltaPut:
    if commit.headInfo.kind != ckHeadPointer or commit.headInfo.trailingDataCells == 0:
      return ApplyResult(ok: false, err: "uvDeltaPut requires Mode 0 Head + >=1 Mode 3 Data cells")
    if not decodeGitRefDeltaPayload(commit.payload, deltaBaseOid, gitDeltaBytes):
      return ApplyResult(ok: false, err: "Malformed uvDeltaPut Git REF_DELTA payload")
    var baseBytes: seq[byte]
    if not store.resolveGitBlobBytes(deltaBaseOid, baseBytes):
      return ApplyResult(ok: false, err: "Unknown or reclaimed Git REF_DELTA base blob")
    if store.packBlobs[deltaBaseOid].chainDepth >= MaxGitDeltaChainDepth:
      return ApplyResult(ok: false, err: "Git REF_DELTA chain depth exceeds MaxGitDeltaChainDepth")
    if not applyGitDelta(baseBytes, gitDeltaBytes, resolvedPayload):
      return ApplyResult(ok: false, err: "Git patch-delta verification failed on uvDeltaPut")
    targetGitBlobOid = gitBlobDigestOnly(resolvedPayload)
    if targetGitBlobOid == deltaBaseOid:
      return ApplyResult(ok: false, err: "Self-referential uvDeltaPut delta rejected")
    isGitRefDelta = true
    hasGitBlob = true
  elif commit.hasPlainPayload:
    resolvedPayload = commit.payload
    hasGitBlob = true
    targetGitBlobOid = gitBlobDigestOnly(resolvedPayload)

  var headCell = commit.headCell
  var rawCells = commit.rawCells
  if sealIngressIpv6 and commit.headInfo.kind == ckHeadPointer:
    headCell = rehomeCellIpv6(headCell, ingressSrcIpv6, commit.headInfo.routeFlags)
    rawCells[0] = headCell

  let c = canonicalC(headCell)
  doAssert c == commit.headInfo.c, "Ingress IPv6 counter-rotation must preserve canonical c!"
  let invariantBytes =
    if commit.headInfo.kind == ckProtectedInline:
      cellAsBytes(headCell)
    else:
      commit.payload

  # Pre-check reducer preconditions BEFORE retaining objects or delta blobs!
  var targetPath = path
  case h.pinnedReducer
  of mrAppendLog:
    targetPath = "log:" & $h.nextLogSeq
    inc h.nextLogSeq
  of mrLwwRegister:
    if path in h.entries:
      let cur = h.entries[path]
      if hlcTick < cur.hlcTick or
         (hlcTick == cur.hlcTick and lexLess(c, cur.canonical)) or
         (hlcTick == cur.hlcTick and c == cur.canonical and cellToString(headCell) <= cellToString(cur.cell)):
        let liveDup = (c in store.objects and store.objects[c].lifecycle != olcReclaimed)
        return ApplyResult(ok: true, dedupHit: liveDup, appliedCell: cur.cell)
  of mrArgTreeCurry:
    discard
  of mrStrict3Way:
    if h.hasHeadCommit and (not hasExpectedParent or expectedParentC != h.headCommitC):
      return store.emitStrict3WayConflictCell(h, c, path)

  let (cellDedup, invDigest) = store.retainCanonicalObject(c, rawCells, invariantBytes)
  var blobDedup = false
  if hasGitBlob:
    if isGitRefDelta:
      blobDedup = store.retainDeltaPackBlob(targetGitBlobOid, deltaBaseOid, gitDeltaBytes,
                                            resolvedPayload.len, storedInCellSlabs = true, carrierC = c)
      inc store.stats.singlePacketGitDeltasApplied
    else:
      blobDedup = store.retainFullPackBlob(targetGitBlobOid, resolvedPayload,
                                           storedInCellSlabs = true, carrierC = c)

  let ringDigest = if hasGitBlob: sha256Digest(resolvedPayload) else: invDigest
  store.recordHandleMapPut(h, targetPath, commit.headInfo.argPath, headCell, c,
                           hasGitBlob, targetGitBlobOid, ringDigest, hlcTick)
  if h.pinnedReducer == mrAppendLog:
    h.logSl2 = sl2Mul(h.logSl2, sl2FromBytes(c))
  elif h.pinnedReducer == mrArgTreeCurry:
    rebuildFlatArgCells(h)
  h.headCommitC = c
  h.hasHeadCommit = true
  ApplyResult(
    ok: true,
    dedupHit: (cellDedup or blobDedup),
    usedGitDelta: isGitRefDelta,
    wireCells: rawCells,
    appliedCell: headCell
  )

proc ingestPacket*(store: RoCaosStore, handleId: string, pkt: RoCaosPacket,
                   defaultPathPrefix: string = "pkt/",
                   sealIngressIpv6: bool = true): seq[ApplyResult] =
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  inc store.stats.packetsIngested
  store.stats.wirePayloadBytesIngested += packetPayloadBytes(pkt)

  let scan = scanAndUnpackCells(pkt.cells)
  store.stats.corruptedCellsIsolated += scan.corruptedCellIndices.len

  for idx, cm in scan.commits:
    let p = defaultPathPrefix & $store.stats.packetsIngested & "_" & $idx
    result.add(store.applyCommitToHandle(
      handleId = handleId,
      commit = cm,
      path = p,
      hlcTick = uint64(store.stats.packetsIngested * 32 + idx),
      ingressSrcIpv6 = pkt.srcIpv6,
      sealIngressIpv6 = sealIngressIpv6
    ))

proc putBulkOrGitDeltaToHandle*(store: RoCaosStore, handleId: string,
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
  ## Unified write path combining `RoCAOS` rotary packet cells with standard Git pack-deltas:
  ##   1. Small writes (`<= 28 B` / `<= 32 B`) -> 1 body-less inline rotary cell.
  ##   2. Edits to an existing file (or `explicitBaseOid`) -> runs Git's 16-byte rolling-window
  ##      `createGitDelta(base, fullPayload)`:
  ##      - If `32 + delta.len <= 864 B` and shrinks payload: sends ONE single-packet `uvDeltaPut`
  ##        rotary commit (`0` external pack-slab bytes!).
  ##      - Else if `fullPayload.len > 864 B` and `delta.len < 75%` of `fullPayload.len`: appends
  ##        a Git `OBJ_REF_DELTA` entry to CAOS's immutable pack-delta slab + `1` `Mode 0` ExtRef cell.
  ##   3. Fresh `<= 864 B` writes -> single-packet `Mode 0 + Mode 3` cell commit.
  ##   4. Fresh `> 864 B` base blobs (or chain depth == 16 anchor) -> appends `OBJ_BLOB` to CAOS's
  ##      immutable pack-delta slab + `1` `Mode 0` ExtRef rotary cell.
  if handleId notin store.handles:
    return ApplyResult(ok: false, err: "Unknown handle: " & handleId)
  let h = store.handles[handleId]

  if checkClaimedReducer and claimedReducer != h.pinnedReducer:
    inc store.stats.reducerHijacksRejected
    return ApplyResult(ok: false, err: "Reducer hijack rejected: handle pins " & $h.pinnedReducer)

  # Determine candidate Git delta base if available and under chain depth cap
  var haveCandidateBase = false
  var candBaseOid: Digest256
  var candBaseBytes: seq[byte]
  if hasExplicitBase and explicitBaseOid in store.packBlobs:
    if store.packBlobs[explicitBaseOid].chainDepth < MaxGitDeltaChainDepth and
       store.resolveGitBlobBytes(explicitBaseOid, candBaseBytes):
      haveCandidateBase = true
      candBaseOid = explicitBaseOid
  elif path in h.entries and h.entries[path].hasGitBlob:
    let prevOid = h.entries[path].gitBlobOid
    if prevOid in store.packBlobs and
       store.packBlobs[prevOid].chainDepth < MaxGitDeltaChainDepth and
       store.resolveGitBlobBytes(prevOid, candBaseBytes):
      haveCandidateBase = true
      candBaseOid = prevOid

  let targetBlobOid = gitBlobDigestOnly(fullPayload)
  # A retained record other records delta against must be replaced by a full one (no cycles).
  if targetBlobOid in store.ghostBases and
     (targetBlobOid notin store.packBlobs or
      store.packBlobs[targetBlobOid].lifecycle == olcReclaimed):
    haveCandidateBase = false
  if haveCandidateBase and targetBlobOid != candBaseOid and fullPayload.len > MaxWideInlineBytes:
    let delta = createGitDelta(candBaseBytes, fullPayload)
    # Fast single-packet `uvDeltaPut` rotary commit whenever `32B base + delta <= 864 B`!
    if delta.len >= 2 and delta.len <= MaxInlineGitRefDeltaBytes and (32 + delta.len) < fullPayload.len:
      let cells = encodeGitRefDeltaCommit(h.ownerAcl, candBaseOid, delta, dstIpv6, argCoords)
      let cm = scanAndUnpackCells(cells).commits[0]
      return store.applyCommitToHandle(
        handleId = handleId,
        commit = cm,
        path = path,
        hlcTick = hlcTick,
        claimedReducer = claimedReducer,
        checkClaimedReducer = checkClaimedReducer,
        expectedParentC = expectedParentC,
        hasExpectedParent = hasExpectedParent
      )
    # Larger delta (`> 832 B`) against an existing external pack-slab base that saves >= 25%
    # over a fresh bulk blob -> CAOS pack-delta slab! (Cell-slab bases `<= 864 B` emit a clean
    # `PackKindFullBase` anchor rather than an unlogged side-channel promotion.)
    if fullPayload.len > MaxSinglePacketPayloadBytes and
       (not store.packBlobs[candBaseOid].storedInCellSlabs) and
       delta.len < (fullPayload.len * 3) div 4:
      let headPtr = makeHeadCell(uvPut, h.ownerAcl, 0, 32'u16, targetBlobOid, dstIpv6, argCoords, externalRef = true)
      doAssert verifyHeadExternalCell(headPtr, 32'u16, targetBlobOid)
      let headC = canonicalC(headPtr)

      var targetPath = path
      case h.pinnedReducer
      of mrAppendLog:
        targetPath = "log:" & $h.nextLogSeq
        inc h.nextLogSeq
      of mrLwwRegister:
        if path in h.entries:
          let cur = h.entries[path]
          if hlcTick < cur.hlcTick or
             (hlcTick == cur.hlcTick and lexLess(headC, cur.canonical)) or
             (hlcTick == cur.hlcTick and headC == cur.canonical and cellToString(headPtr) <= cellToString(cur.cell)):
            let liveDup = (headC in store.objects and store.objects[headC].lifecycle != olcReclaimed)
            return ApplyResult(ok: true, dedupHit: liveDup, appliedCell: cur.cell)
      of mrArgTreeCurry:
        discard
      of mrStrict3Way:
        if h.hasHeadCommit and (not hasExpectedParent or expectedParentC != h.headCommitC):
          return store.emitStrict3WayConflictCell(h, headC, path)

      let (headDedup, _) = store.retainCanonicalObject(headC, @[headPtr], @(targetBlobOid))
      let blobDedup = store.retainDeltaPackBlob(targetBlobOid, candBaseOid, delta,
                                                fullPayload.len, storedInCellSlabs = false)
      inc store.stats.packSlabGitDeltasApplied
      let ringDigest = sha256Digest(fullPayload)
      store.recordHandleMapPut(h, targetPath, argCoords, headPtr, headC,
                               true, targetBlobOid, ringDigest, hlcTick)
      if h.pinnedReducer == mrAppendLog:
        h.logSl2 = sl2Mul(h.logSl2, sl2FromBytes(headC))
      elif h.pinnedReducer == mrArgTreeCurry:
        rebuildFlatArgCells(h)
      h.headCommitC = headC
      h.hasHeadCommit = true
      return ApplyResult(
        ok: true,
        dedupHit: (headDedup or blobDedup),
        usedGitDelta: true,
        wireCells: @[headPtr],
        appliedCell: headPtr
      )

  # Non-delta path: `<= 864 B` single-packet commit, or `> 864 B` base blob in CAOS pack-delta slab
  if fullPayload.len <= MaxSinglePacketPayloadBytes:
    let cells = encodeSinglePacketCommit(uvPut, h.ownerAcl, fullPayload, dstIpv6, argCoords,
                                         preferArgTreeInline = preferArgTreeInline)
    let cm = scanAndUnpackCells(cells).commits[0]
    return store.applyCommitToHandle(
      handleId = handleId,
      commit = cm,
      path = path,
      hlcTick = hlcTick,
      claimedReducer = claimedReducer,
      checkClaimedReducer = checkClaimedReducer,
      expectedParentC = expectedParentC,
      hasExpectedParent = hasExpectedParent
    )

  # Bulk base blob `> 864 B` stored in CAOS pack-delta slab + 1 `Mode 0` ExtRef rotary cell:
  let headPtr = makeHeadCell(uvPut, h.ownerAcl, 0, 32'u16, targetBlobOid, dstIpv6, argCoords, externalRef = true)
  doAssert verifyHeadExternalCell(headPtr, 32'u16, targetBlobOid)
  let headC = canonicalC(headPtr)

  var targetPath = path
  case h.pinnedReducer
  of mrAppendLog:
    targetPath = "log:" & $h.nextLogSeq
    inc h.nextLogSeq
  of mrLwwRegister:
    if path in h.entries:
      let cur = h.entries[path]
      if hlcTick < cur.hlcTick or
         (hlcTick == cur.hlcTick and lexLess(headC, cur.canonical)) or
         (hlcTick == cur.hlcTick and headC == cur.canonical and cellToString(headPtr) <= cellToString(cur.cell)):
        let liveDup = (headC in store.objects and store.objects[headC].lifecycle != olcReclaimed)
        return ApplyResult(ok: true, dedupHit: liveDup, appliedCell: cur.cell)
  of mrArgTreeCurry:
    discard
  of mrStrict3Way:
    if h.hasHeadCommit and (not hasExpectedParent or expectedParentC != h.headCommitC):
      return store.emitStrict3WayConflictCell(h, headC, path)

  let (headDedup, _) = store.retainCanonicalObject(headC, @[headPtr], @(targetBlobOid))
  let blobDedup = store.retainFullPackBlob(targetBlobOid, fullPayload, storedInCellSlabs = false)
  let ringDigest = sha256Digest(fullPayload)
  store.recordHandleMapPut(h, targetPath, argCoords, headPtr, headC,
                           true, targetBlobOid, ringDigest, hlcTick)
  if h.pinnedReducer == mrAppendLog:
    h.logSl2 = sl2Mul(h.logSl2, sl2FromBytes(headC))
  elif h.pinnedReducer == mrArgTreeCurry:
    rebuildFlatArgCells(h)
  h.headCommitC = headC
  h.hasHeadCommit = true
  ApplyResult(
    ok: true,
    dedupHit: (headDedup or blobDedup),
    usedGitDelta: false,
    wireCells: @[headPtr],
    appliedCell: headPtr
  )

proc curryArgTreeHandles*(store: RoCaosStore, dstHandleId, baseHandleId, overlayHandleId: string,
                          mountPrefix: string, mountLevel: int, shiftOffset: int): RoCaosHandle =
  ## Curries `overlay` onto `base` into `dst` by counter-rotating `theta[27 + mountLevel]`
  ## on every overlay cell (`Mode 50` inline or `Mode 0` pointer) in O(1) per cell (~19 ns):
  ##   - Safe under self-aliasing (`dstHandleId == baseHandleId` or `overlayHandleId`),
  ##   - Zero rehashing of `c[0..31]` (`100%` canonical-`c` deduplication hit on every cell!),
  ##   - Zero interior Git `tree` objects ever minted!
  let baseH = store.handles[baseHandleId]
  let overH = store.handles[overlayHandleId]
  doAssert baseH.pinnedReducer == mrArgTreeCurry and overH.pinnedReducer == mrArgTreeCurry

  var baseSnap: seq[HandleEntry]
  for _, ent in baseH.entries: baseSnap.add(ent)
  var overSnap: seq[HandleEntry]
  for _, ent in overH.entries: overSnap.add(ent)

  result =
    if dstHandleId in store.handles:
      store.handles[dstHandleId]
    else:
      store.registerHandle(dstHandleId, mrArgTreeCurry, baseH.ownerAcl)
  doAssert result.pinnedReducer == mrArgTreeCurry, "Destination handle must pin mrArgTreeCurry"

  if dstHandleId != baseHandleId:
    for ent in baseSnap:
      doAssert store.ensureCanonicalCellsLoaded(ent.canonical)
      let rec = store.objects[ent.canonical]
      discard store.retainCanonicalObject(ent.canonical, rec.rawCells, rec.invariantBytes)
      if ent.hasGitBlob:
        store.retainExistingPackBlobRef(ent.gitBlobOid)
      store.recordHandleMapPut(result, ent.path, ent.argCoords, ent.cell, ent.canonical,
                               ent.hasGitBlob, ent.gitBlobOid, ent.payloadDigest, ent.hlcTick)

  let cleanPrefix = if mountPrefix.endsWith("/"): mountPrefix else: mountPrefix & "/"
  for ent in overSnap:
    let rotatedCell = curryCellArgPath(ent.cell, mountLevel, shiftOffset)
    let rotInfo = inspectCell(rotatedCell)
    doAssert rotInfo.integrityOk, "Rotated ArgTree cell must preserve full integrity"
    doAssert rotInfo.c == ent.canonical, "Rotated ArgTree cell must preserve canonical c identically!"
    let mountedPath = cleanPrefix & (if ent.path.startsWith("/"): ent.path[1 .. ^1] else: ent.path)
    doAssert store.ensureCanonicalCellsLoaded(ent.canonical)
    let origRec = store.objects[ent.canonical]
    var rotCells = origRec.rawCells
    if rotCells.len > 0: rotCells[0] = rotatedCell else: rotCells = @[rotatedCell]
    let (dedup, _) = store.retainCanonicalObject(ent.canonical, rotCells, origRec.invariantBytes)
    doAssert dedup, "Curried ArgTree cell must hit canonical-c deduplication!"
    if ent.hasGitBlob:
      store.retainExistingPackBlobRef(ent.gitBlobOid)
    store.recordHandleMapPut(result, mountedPath, rotInfo.argPath, rotatedCell,
                             ent.canonical, ent.hasGitBlob, ent.gitBlobOid,
                             ent.payloadDigest, ent.hlcTick + 1'u64)

  rebuildFlatArgCells(result)

proc sealHandle*(store: RoCaosStore, handleId: string): tuple[sealCell: RoCaosCell, netDiffCount: int] =
  let h = store.handles[handleId]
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

  applyNetDiffsToSolid(h.solidRing, netDiffs)
  h.solidDiffsExpandedTotal += netDiffs.len
  h.pendingDiffs.clear()
  h.liquidOpsSinceSeal = 0

  let projected = projectSolidToLiquid(h.solidRing)
  doAssert projected.lanes == h.liquidRing.lanes,
    "Two-Gear invariant violated: pi(SolidSisRing1024) must equal LiquidRing16!"

  let solidBytes = serializeSolidRing(h.solidRing)
  let liqCheck16 = liquidRingCheck16(h.liquidRing)
  let sealCell = makeSealOrConflictCell(
    ThetaSealSis,
    reducerId = uint8(ord(h.pinnedReducer)),
    readerAcl = h.ownerAcl,
    sealMaterial = solidBytes,
    auxCheck16 = liqCheck16,
    epochOrSyndrome = uint32(store.currentEpoch)
  )
  h.sealCells.add(sealCell)
  store.appendCellsToSlab([sealCell])
  inc store.stats.sealsEmitted
  (sealCell, netDiffs.len)

proc deleteHandleEntry*(store: RoCaosStore, handleId: string, path: string): bool =
  let h = store.handles[handleId]
  if h.pinnedReducer == mrAppendLog:
    return false
  if path notin h.entries:
    return false
  let old = h.entries[path]
  h.liquidRing.removeEntry(path, old.payloadDigest)
  inc h.liquidOpsSinceSeal
  store.releaseCanonicalRef(old.canonical)
  if old.hasGitBlob:
    store.releasePackBlobRef(old.gitBlobOid)
  if path notin h.pendingDiffs:
    h.pendingDiffs[path] = PendingKeyDiff(
      hadAtLastSeal: true,
      digestAtLastSeal: old.payloadDigest,
      hasNow: false
    )
  else:
    var pd = h.pendingDiffs[path]
    pd.hasNow = false
    h.pendingDiffs[path] = pd
  h.entries.del(path)
  if h.pinnedReducer == mrArgTreeCurry:
    rebuildFlatArgCells(h)
  true

# ---------------------------------------------------------------------------
# 2B. First-Class Full `256-Bit` Git Objects (`blob`, `tree`, `commit`, `160000` Gitlinks)
# ---------------------------------------------------------------------------

func parseRawGitObjectHeader*(rawGitObj: openArray[byte]): tuple[
    ok: bool, kind: GitObjectKind, bodyOffset: int, bodyLen: int, err: string] =
  var spaceIdx = -1
  var nulIdx = -1
  let scanCap = min(rawGitObj.len, 64)
  for i in 0 ..< scanCap:
    if rawGitObj[i] == byte(ord(' ')) and spaceIdx < 0:
      spaceIdx = i
    elif rawGitObj[i] == 0'u8:
      nulIdx = i
      break
  if spaceIdx <= 0 or nulIdx <= spaceIdx + 1:
    return (false, gokBlob, 0, 0, "Malformed Git object header: expected '<type> <size>\\0'")
  var kindStr = newString(spaceIdx)
  for i in 0 ..< spaceIdx:
    kindStr[i] = char(rawGitObj[i])
  var kind: GitObjectKind
  case kindStr
  of "blob":   kind = gokBlob
  of "tree":   kind = gokTree
  of "commit": kind = gokCommit
  else:
    return (false, gokBlob, 0, 0, "Unsupported Git object type: " & kindStr)

  let sizeLen = nulIdx - (spaceIdx + 1)
  if sizeLen > 12:
    return (false, kind, 0, 0, "Git object size header exceeds maximum digits")
  if sizeLen > 1 and rawGitObj[spaceIdx + 1] == byte(ord('0')):
    return (false, kind, 0, 0, "Non-canonical leading zero in Git object size header")
  var parsedSize = 0'i64
  for i in (spaceIdx + 1) ..< nulIdx:
    let ch = char(rawGitObj[i])
    if ch notin {'0' .. '9'}:
      return (false, kind, 0, 0, "Invalid digit in Git object size header")
    parsedSize = parsedSize * 10'i64 + int64(ord(ch) - ord('0'))
  let bodyOff = nulIdx + 1
  let actualBodyLen = rawGitObj.len - bodyOff
  if parsedSize != int64(actualBodyLen):
    return (false, kind, 0, 0, "Git object size mismatch: header=" & $parsedSize & " actual=" & $actualBodyLen)
  (true, kind, bodyOff, actualBodyLen, "")

func gitTreeEntryCmp*(mode1, name1, mode2, name2: string): int =
  ## Exact unsigned-byte comparator matching Git `tree.c` `base_name_compare`:
  ## ONLY `40000` (`S_ISDIR`) compares with an implicit trailing `'/'` (`0x2F`);
  ## `160000` gitlinks and regular/executable/symlink files compare by bare `name`.
  let minLen = min(name1.len, name2.len)
  for i in 0 ..< minLen:
    let b1 = ord(name1[i])
    let b2 = ord(name2[i])
    if b1 != b2:
      return if b1 < b2: -1 else: 1
  let c1 =
    if name1.len > minLen: ord(name1[minLen])
    elif mode1 == "40000": ord('/')
    else: 0
  let c2 =
    if name2.len > minLen: ord(name2[minLen])
    elif mode2 == "40000": ord('/')
    else: 0
  if c1 < c2: -1
  elif c1 > c2: 1
  else: 0

func validateGitIdentTimestampTz(identVal: string): bool =
  ## Validates canonical Git `<name> <<email>> <unix-seconds> <+|-><4-digits>` format.
  let lt = identVal.find('<')
  if lt < 0:
    return false
  let gt = identVal.find('>', lt + 1)
  if gt < 0 or identVal.find('<', lt + 1) >= 0 or identVal.find('>', gt + 1) >= 0:
    return false
  if gt + 2 >= identVal.len or identVal[gt + 1] != ' ':
    return false
  let tail = identVal[(gt + 2) .. ^1]
  let sp = tail.find(' ')
  if sp <= 0 or sp > 16:
    return false
  for i in 0 ..< sp:
    if tail[i] notin {'0' .. '9'}:
      return false
  let tz = tail[(sp + 1) .. ^1]
  if tz.len != 5 or tz[0] notin {'+', '-'}:
    return false
  for i in 1 ..< 5:
    if tz[i] notin {'0' .. '9'}:
      return false
  true

func parseGitTreeBody*(body: openArray[byte],
                       outEntries: var seq[GitTreeEntry],
                       outErr: var string,
                       sha1: bool = false): bool =
  let oidLen = if sha1: 20 else: 32
  outEntries = @[]
  var seenNames = initHashSet[string]()
  var hasPrev = false
  var prevMode = ""
  var prevName = ""
  var pos = 0
  while pos < body.len:
    var sp = pos
    while sp < body.len and body[sp] != byte(ord(' ')) and (sp - pos) <= 8:
      inc sp
    if sp >= body.len or body[sp] != byte(ord(' ')) or sp == pos:
      outErr = "Malformed Git tree entry mode"
      return false
    var mode = newString(sp - pos)
    for i in 0 ..< (sp - pos):
      mode[i] = char(body[pos + i])
    if mode notin ["40000", "100644", "100755", "120000", "160000"]:
      outErr = "Invalid Git tree entry mode: " & mode
      return false

    let nameStart = sp + 1
    var nul = nameStart
    while nul < body.len and body[nul] != 0'u8:
      if body[nul] == byte(ord('/')):
        outErr = "Invalid '/' inside Git tree entry name"
        return false
      inc nul
    if nul >= body.len or nul == nameStart:
      outErr = "Empty or unterminated Git tree entry name"
      return false
    var name = newString(nul - nameStart)
    for i in 0 ..< (nul - nameStart):
      name[i] = char(body[nameStart + i])
    if name == "." or name == ".." or name.toLowerAscii() == ".git":
      outErr = "Reserved '.', '..', or '.git' Git tree entry name rejected"
      return false
    if name in seenNames:
      outErr = "Duplicate Git tree entry name: " & name
      return false
    if hasPrev and gitTreeEntryCmp(prevMode, prevName, mode, name) >= 0:
      outErr = "Non-canonical Git tree entry sort order at '" & name & "'"
      return false
    seenNames.incl(name)
    hasPrev = true
    prevMode = mode
    prevName = name

    let oidStart = nul + 1
    if oidStart + oidLen > body.len:
      outErr = "Truncated " & (if sha1: "20-byte SHA-1" else: "32-byte SHA-256") &
               " OID in Git tree entry"
      return false
    var childOid: Digest256
    if sha1:
      var short: Digest160
      for i in 0 ..< 20:
        short[i] = body[oidStart + i]
      childOid = widenOid160(short)
    else:
      for i in 0 ..< 32:
        childOid[i] = body[oidStart + i]
      if isSha1Key(childOid):
        outErr = "Reserved SHA-1 key form in SHA-256 Git tree entry"
        return false
    outEntries.add(GitTreeEntry(mode: mode, name: name, childOid: childOid))
    pos = oidStart + oidLen
  outErr = ""
  true

func parseCommitOid(val: string, sha1: bool, outOid: var Digest256): bool =
  if sha1:
    var short: Digest160
    if not parseHexDigest160(val, short):
      return false
    outOid = widenOid160(short)
    return true
  parseHexDigest256(val, outOid) and not isSha1Key(outOid)

func parseGitCommitBody*(body: openArray[byte],
                         outTreeOid: var Digest256,
                         outParents: var seq[Digest256],
                         outErr: var string,
                         sha1: bool = false): bool =
  outParents = @[]
  if body.len == 0:
    outErr = "Empty Git commit body"
    return false
  var headerEnd = body.len
  for i in 0 ..< body.len:
    if body[i] == 0'u8:
      outErr = "NUL byte forbidden in Git commit object"
      return false
    if i + 1 < body.len and body[i] == byte(ord('\n')) and body[i + 1] == byte(ord('\n')):
      headerEnd = i
      break
  var headerStr = newString(headerEnd)
  for i in 0 ..< headerEnd:
    headerStr[i] = char(body[i])

  var hasTree = false
  var hasAuthor = false
  var hasCommitter = false
  let lines = headerStr.split('\n')
  for idx, line in lines:
    if line.len == 0:
      continue
    if line.startsWith(" "):
      # Multi-line continuation header (e.g. gpgsig)
      continue
    let sp = line.find(' ')
    if sp <= 0:
      outErr = "Malformed Git commit header line"
      return false
    let key = line[0 ..< sp]
    let val = line[(sp + 1) .. ^1]
    case key
    of "tree":
      if hasTree or idx != 0:
        outErr = "Git commit must begin with exactly one 'tree <64-hex>' header"
        return false
      if not parseCommitOid(val, sha1, outTreeOid):
        outErr = "Invalid " & (if sha1: "40" else: "64") & "-hex tree OID in Git commit header"
        return false
      hasTree = true
    of "parent":
      if hasAuthor or hasCommitter:
        outErr = "Git commit 'parent' header must precede 'author'/'committer'"
        return false
      var pOid: Digest256
      if not parseCommitOid(val, sha1, pOid):
        outErr = "Invalid " & (if sha1: "40" else: "64") & "-hex parent OID in Git commit header"
        return false
      outParents.add(pOid)
    of "author":
      if hasAuthor or hasCommitter:
        outErr = "Duplicate or out-of-order 'author' header in Git commit"
        return false
      if not validateGitIdentTimestampTz(val):
        outErr = "Malformed 'author' identity/timestamp/timezone in Git commit header"
        return false
      hasAuthor = true
    of "committer":
      if (not hasAuthor) or hasCommitter:
        outErr = "Duplicate or out-of-order 'committer' header in Git commit"
        return false
      if not validateGitIdentTimestampTz(val):
        outErr = "Malformed 'committer' identity/timestamp/timezone in Git commit header"
        return false
      hasCommitter = true
    else:
      discard

  if not hasTree:
    outErr = "Missing 'tree' header in Git commit"
    return false
  if not hasAuthor or not hasCommitter:
    outErr = "Missing 'author' or 'committer' header in Git commit"
    return false
  outErr = ""
  true

func serializeTreeRecipe*(entries: openArray[GitTreeEntry], sha1: bool): seq[byte] =
  ## Exact canonical Git tree body. Callers validate order, modes, names and closure first.
  for te in entries:
    for ch in te.mode & " " & te.name & "\0": result.add(byte(ord(ch)))
    if sha1:
      result.add(@(narrowOid160(te.childOid)))
    else:
      result.add(@(te.childOid))

proc gitObjectBody*(store: RoCaosStore, oid256: Digest256, body: var seq[byte]): bool =
  ## The body of a tree or commit, from the cache, the recipe or (cold records) the slab.
  if oid256 notin store.gitObjects256.hot:
    if oid256 notin store.gitObjects256 or store.packPayloadLoader == nil:
      return false
    let cold = store.gitObjects256.peek(oid256)
    var rpkKind: uint8
    return store.packPayloadLoader(cold.diskSegId, cold.diskRecOffset, oid256, false,
                                   rpkKind, body) and
      body.len == cold.uncompressedLen and
      gitObjectKey(gitKindString(cold.kind), body, isSha1Key(oid256)).digest == oid256
  if not store.ensureGitObjectContentLoaded(oid256):
    return false
  let grec = store.gitObjects256[oid256]
  body =
    if grec.isTreeRecipe: serializeTreeRecipe(grec.treeEntries, isSha1Key(oid256))
    else: grec.rawContent
  true

proc ensureGitObjectContentLoaded*(store: RoCaosStore, oid256: Digest256): bool =
  if oid256 notin store.gitObjects256:
    return false
  var grec = store.gitObjects256.peek(oid256)
  if grec.lifecycle == olcReclaimed:
    return false
  if grec.kind == gokBlob:
    return store.ensurePackBlobLoaded(oid256)
  if oid256 notin store.gitObjects256.hot: ## cold: verify the record, cache nothing
    var body: seq[byte]
    return store.gitObjectBody(oid256, body)
  grec = store.gitObjects256[oid256]
  if grec.isTreeRecipe:
    if grec.kind != gokTree or grec.hasDiskLoc:
      return false
    let body = serializeTreeRecipe(grec.treeEntries, isSha1Key(oid256))
    if body.len != grec.uncompressedLen or
       gitObjectKey("tree", body, isSha1Key(oid256)).digest != oid256:
      return false
    # Do not cache duplicate bytes: the recipe is the persistent representation.
    return true
  if grec.contentLoaded:
    return true
  if grec.hasDiskLoc and store.packPayloadLoader != nil:
    var rpkKind: uint8
    var loadedBytes: seq[byte]
    if not store.packPayloadLoader(grec.diskSegId, grec.diskRecOffset, oid256, false,
                                   rpkKind, loadedBytes):
      return false
    if loadedBytes.len != grec.uncompressedLen:
      return false
    if gitObjectKey(gitKindString(grec.kind), loadedBytes, isSha1Key(oid256)).digest != oid256:
      return false
    grec.rawContent = loadedBytes
    grec.contentLoaded = true
    store.gitObjects256[oid256] = grec
    return true
  false

proc reviveSingleBlobAndBaseChain(store: RoCaosStore, blobOid: Digest256) =
  var cur = blobOid
  var depth = 0
  while cur in store.packBlobs and depth <= MaxGitDeltaChainDepth + 1:
    inc depth
    var brec = store.packBlobs[cur]
    if brec.lifecycle == olcReclaimed:
      break
    if brec.lifecycle == olcTombstoned:
      brec.lifecycle = olcLive
      brec.tombstonedEpoch = -1
      dec store.stats.tombstonedObjects
      inc store.stats.revivedObjects
    brec.lastTouchedEpoch = max(brec.lastTouchedEpoch, store.currentEpoch)
    store.packBlobs[cur] = brec
    store.syncBlobToGitObjects256(cur, brec.uncompressedLen)
    if brec.storedInCellSlabs:
      for cc in brec.carrierCells:
        if cc in store.objects and store.objects[cc].lifecycle == olcTombstoned:
          var orec = store.objects[cc]
          orec.lifecycle = olcLive
          orec.tombstonedEpoch = -1
          store.objects[cc] = orec
          dec store.stats.tombstonedObjects
          inc store.stats.revivedObjects
    if brec.kind == pskGitDelta:
      cur = brec.baseBlobOid
    else:
      break

type CommitRefClass* = enum
  crcBounded ## `refs/heads/*`, `refs/cogora/*`: history up to the horizon
  crcExact   ## `refs/tags/*`, `refs/rocaos/*`: the target commit and its tree only
  crcFull    ## Any other ref keeps its whole history

func commitRefClass*(refName: string): CommitRefClass =
  var name = refName
  if name.startsWith(Sha1RefPrefix):
    name = name[Sha1RefPrefix.len .. ^1]
  if name.startsWith("refs/heads/") or name.startsWith("refs/cogora/"): crcBounded
  elif name.startsWith("refs/tags/") or name.startsWith("refs/rocaos/"): crcExact
  else: crcFull

func refParentBudget*(store: RoCaosStore, refName: string): int =
  ## Parent edges a pin of `refName` may revive (`high(int)` = all).
  if store.commitHorizonDepth <= 0: return high(int)
  case commitRefClass(refName)
  of crcBounded: store.commitHorizonDepth
  of crcExact: 0
  of crcFull: high(int)

proc followsParent*(store: RoCaosStore, parent: Digest256): bool =
  ## Whether an export of a commit includes `parent`. In a shallow store a parent that was
  ## reclaimed, or tombstoned beyond the horizon, is a boundary.
  not store.historyShallow or
    (parent in store.gitObjects256 and store.gitObjects256.peek(parent).lifecycle == olcLive)

proc reviveGitObjectClosure*(store: RoCaosStore, rootOid: Digest256,
                             parentBudget: int = -1): bool =
  ## Transitively revives `rootOid` and any `olcTombstoned` descendants/parents/gitlinks/delta-bases
  ## back to `olcLive` (`P5` tombstone revival preserving `P2` write-barrier closure).
  if rootOid notin store.gitObjects256:
    return false
  if store.gitObjects256[rootOid].lifecycle == olcReclaimed:
    return false
  # Breadth first, remembering how many parent edges are left: with a horizon, a revival must
  # not bring back history beyond it (every ref update would otherwise restart its grace window).
  let budget =
    if parentBudget >= 0: parentBudget
    elif store.commitHorizonDepth > 0: store.commitHorizonDepth
    else: high(int)
  let gitlinkBudget = if store.commitHorizonDepth > 0: 0 else: high(int)
  var queue = [(oid: rootOid, budget: budget)].toDeque
  var visited = initTable[Digest256, int]()
  var revivedAny = false
  while queue.len > 0:
    let (oid, left) = queue.popFirst()
    if visited.getOrDefault(oid, -1) >= left or oid notin store.gitObjects256:
      continue
    visited[oid] = left
    var grec = store.gitObjects256[oid]
    if grec.lifecycle == olcReclaimed:
      continue
    if grec.kind == gokBlob:
      if grec.lifecycle == olcTombstoned:
        revivedAny = true
      store.reviveSingleBlobAndBaseChain(oid)
    else:
      if grec.lifecycle == olcTombstoned:
        grec.lifecycle = olcLive
        grec.tombstonedEpoch = -1
        dec store.stats.tombstonedObjects
        inc store.stats.revivedObjects
        revivedAny = true
      grec.lastTouchedEpoch = max(grec.lastTouchedEpoch, store.currentEpoch)
      store.gitObjects256[oid] = grec
      case grec.kind
      of gokTree:
        for te in grec.treeEntries:
          if te.childOid in store.gitObjects256 and
             store.gitObjects256[te.childOid].lifecycle != olcReclaimed:
            queue.addLast((te.childOid, (if te.mode == "160000": gitlinkBudget else: 0)))
      of gokCommit:
        queue.addLast((grec.commitTreeOid, 0))
        if left > 0:
          for p in grec.commitParents:
            queue.addLast((p, (if left == high(int): left else: left - 1)))
      of gokBlob:
        discard
  revivedAny

proc setCommitHorizon*(store: RoCaosStore, maxParentDepth: int) =
  ## Sets the horizon and revives history that the new one reaches again: a commit within it
  ## must be readable, not only protected.
  store.commitHorizonDepth = max(0, maxParentDepth)
  if store.commitHorizonDepth > 0:
    store.historyShallow = true
  for refName, target in store.gitRefs256:
    discard store.reviveGitObjectClosure(target, store.refParentBudget(refName))

proc validateParsedGitGraphClosureP2*(store: RoCaosStore, kind: GitObjectKind,
                                      treeEntries: openArray[GitTreeEntry],
                                      commitTreeOid: Digest256,
                                      commitParents: openArray[Digest256],
                                      outErr: var string): bool =
  outErr = ""
  case kind
  of gokBlob:
    return true
  of gokTree:
    for te in treeEntries:
      if te.mode == "160000":
        if te.childOid in store.gitObjects256 and
           store.gitObjects256.peek(te.childOid).lifecycle != olcReclaimed:
          if store.gitObjects256.peek(te.childOid).kind != gokCommit:
            outErr = "P2 closure violation: 160000 gitlink '" & te.name & "' targets non-commit object"
            return false
      elif te.mode == "40000":
        if te.childOid notin store.gitObjects256 or
           store.gitObjects256.peek(te.childOid).lifecycle == olcReclaimed:
          outErr = "P2 closure violation: missing subtree " & oidHex(te.childOid) &
                   " for '" & te.name & "'"
          return false
        if store.gitObjects256.peek(te.childOid).kind != gokTree:
          outErr = "P2 closure violation: directory entry '" & te.name & "' targets non-tree object"
          return false
      else:
        if te.childOid notin store.gitObjects256 or
           store.gitObjects256.peek(te.childOid).lifecycle == olcReclaimed:
          outErr = "P2 closure violation: missing blob " & oidHex(te.childOid) &
                   " for '" & te.name & "'"
          return false
        if store.gitObjects256.peek(te.childOid).kind != gokBlob:
          outErr = "P2 closure violation: file entry '" & te.name & "' targets non-blob object"
          return false
    return true
  of gokCommit:
    if commitTreeOid notin store.gitObjects256 or
       store.gitObjects256.peek(commitTreeOid).lifecycle == olcReclaimed:
      outErr = "P2 closure violation: commit references missing root tree " & oidHex(commitTreeOid)
      return false
    if store.gitObjects256.peek(commitTreeOid).kind != gokTree:
      outErr = "P2 closure violation: commit 'tree' header targets non-tree object"
      return false
    for pOid in commitParents:
      if pOid notin store.gitObjects256 or
         store.gitObjects256.peek(pOid).lifecycle == olcReclaimed:
        outErr = "P2 closure violation: commit references missing parent commit " & oidHex(pOid)
        return false
      if store.gitObjects256.peek(pOid).kind != gokCommit:
        outErr = "P2 closure violation: commit 'parent' header targets non-commit object"
        return false
    return true

proc validateGitObjectClosureP2*(store: RoCaosStore, kind: GitObjectKind,
                                 body: openArray[byte],
                                 outTreeEntries: var seq[GitTreeEntry],
                                 outCommitTree: var Digest256,
                                 outCommitParents: var seq[Digest256],
                                 outErr: var string,
                                 sha1: bool = false): bool =
  ## Enforces CAOS `P2` write-barrier referential closure before persisting `tree` or `commit`.
  outTreeEntries = @[]
  outCommitTree = default(Digest256)
  outCommitParents = @[]
  outErr = ""
  case kind
  of gokBlob:
    return true
  of gokTree:
    if not parseGitTreeBody(body, outTreeEntries, outErr, sha1):
      return false
  of gokCommit:
    if not parseGitCommitBody(body, outCommitTree, outCommitParents, outErr, sha1):
      return false
  store.validateParsedGitGraphClosureP2(kind, outTreeEntries, outCommitTree, outCommitParents, outErr)

proc probeGitObject256*(store: RoCaosStore, oid256: Digest256,
                        countTouch: bool = false): tuple[status: GitObjectStatus, epochAdvanced: bool] =
  if oid256 notin store.gitObjects256:
    return (gosMissing, false)
  let grec = store.gitObjects256.peek(oid256)
  if grec.lifecycle == olcReclaimed:
    return (gosReclaimed, false)
  var advanced = false
  if countTouch and store.currentEpoch > grec.lastTouchedEpoch:
    store.gitObjects256.edit(oid256).lastTouchedEpoch = store.currentEpoch
    if oid256 in store.packBlobs:
      store.packBlobs.edit(oid256).lastTouchedEpoch = store.currentEpoch
    advanced = true
  ((if grec.lifecycle == olcTombstoned: gosTombstonedRecoverable else: gosLive), advanced)

proc getGitObject256InMemory*(store: RoCaosStore, oid256: Digest256,
                              allowTombstoned: bool = false,
                              countTouch: bool = true): tuple[
                                ok: bool, kind: GitObjectKind, content: seq[byte],
                                serializedGitObject: seq[byte], epochAdvanced: bool] =
  if oid256 notin store.gitObjects256:
    return
  let grec = store.gitObjects256.peek(oid256)
  if grec.lifecycle == olcReclaimed:
    return
  if grec.lifecycle == olcTombstoned and (not allowTombstoned):
    return

  var body: seq[byte]
  case grec.kind
  of gokBlob:
    if not store.resolveGitBlobBytes(oid256, body):
      return
  of gokTree, gokCommit:
    if not store.gitObjectBody(oid256, body):
      return

  let (computedOid, fullRaw) = gitObjectKey(gitKindString(grec.kind), body, isSha1Key(oid256))
  if computedOid != oid256:
    return

  let (_, advanced) = store.probeGitObject256(oid256, countTouch = countTouch)
  (true, grec.kind, body, fullRaw, advanced)

proc setPackBlobDiskLoc*(store: RoCaosStore, oid256: Digest256, segId: uint32, offset: uint64) =
  if oid256 in store.packBlobs and not store.packBlobs[oid256].storedInCellSlabs:
    var brec = store.packBlobs[oid256]
    brec.hasDiskLoc = true
    brec.diskSegId = segId
    brec.diskRecOffset = offset
    store.packBlobs[oid256] = brec
  if oid256 in store.gitObjects256:
    var grec = store.gitObjects256[oid256]
    # A slab record (a retained delta base of the same id) supersedes a recipe.
    grec.isTreeRecipe = false
    grec.hasDiskLoc = true
    grec.diskSegId = segId
    grec.diskRecOffset = offset
    store.gitObjects256[oid256] = grec

proc setCanonicalCellDiskSpan*(store: RoCaosStore, c: CanonicalC32, startIdx: uint64, count: uint16) =
  if c in store.objects:
    var orec = store.objects[c]
    orec.hasDiskCellSpan = true
    orec.diskCellStartIdx = startIdx
    orec.diskCellCount = count
    store.objects[c] = orec

proc registerDirectGitObject256*(store: RoCaosStore,
                                 kind: GitObjectKind,
                                 oid256: Digest256,
                                 content: seq[byte],
                                 treeEntries: seq[GitTreeEntry],
                                 commitTreeOid: Digest256,
                                 commitParents: seq[Digest256],
                                 hasDiskLoc: bool = false,
                                 diskSegId: uint32 = 0'u32,
                                 diskRecOffset: uint64 = 0'u64): bool =
  ## Persists a validated `blob`, `tree`, or `commit` in `store.gitObjects256` (and `store.packBlobs`
  ## for `gokBlob`), reviving any `olcTombstoned` referenced children/parents (`P5`).
  ## Returns `true` if `oid256` already existed as a non-reclaimed object (dedup/revival hit).
  case kind
  of gokTree:
    for te in treeEntries:
      if te.childOid in store.gitObjects256 and
         store.gitObjects256[te.childOid].lifecycle != olcReclaimed:
        discard store.reviveGitObjectClosure(te.childOid)
  of gokCommit:
    discard store.reviveGitObjectClosure(commitTreeOid)
    let parentBudget =
      if store.commitHorizonDepth > 0: store.commitHorizonDepth - 1 else: -1
    for p in commitParents:
      discard store.reviveGitObjectClosure(p, parentBudget)
  of gokBlob:
    discard

  if kind == gokBlob:
    let existed = (oid256 in store.packBlobs and store.packBlobs[oid256].lifecycle != olcReclaimed)
    discard store.retainFullPackBlob(oid256, content, storedInCellSlabs = false, addRef = false)
    if hasDiskLoc:
      store.setPackBlobDiskLoc(oid256, diskSegId, diskRecOffset)
    return existed

  if oid256 in store.gitObjects256 and store.gitObjects256[oid256].lifecycle != olcReclaimed:
    discard store.reviveGitObjectClosure(oid256)
    var grec = store.gitObjects256[oid256]
    if not grec.contentLoaded and oid256 in store.gitObjects256.hot:
      grec.rawContent = content
      grec.contentLoaded = true
    if hasDiskLoc and (not grec.hasDiskLoc):
      grec.hasDiskLoc = true
      grec.diskSegId = diskSegId
      grec.diskRecOffset = diskRecOffset
    store.gitObjects256[oid256] = grec
    return true

  store.gitObjects256[oid256] = GitObject256Record(
    oid256: oid256,
    kind: kind,
    lifecycle: olcLive,
    createdEpoch: store.currentEpoch,
    tombstonedEpoch: -1,
    lastTouchedEpoch: store.currentEpoch,
    uncompressedLen: content.len,
    backedByPackBlobs: false,
    hasDiskLoc: hasDiskLoc,
    diskSegId: diskSegId,
    diskRecOffset: diskRecOffset,
    contentLoaded: true,
    rawContent: content,
    treeEntries: treeEntries,
    commitTreeOid: commitTreeOid,
    commitParents: commitParents
  )
  false

proc registerTreeRecipe*(store: RoCaosStore, oid: Digest256,
                         entries: seq[GitTreeEntry]): bool =
  ## Same graph/lifecycle as a posted tree, but its sorted entry vector is the sole body.
  ## First retained representation wins; a prior slab-backed tree need not be replaced.
  let body = serializeTreeRecipe(entries, isSha1Key(oid))
  var parsed: seq[GitTreeEntry]
  var err: string
  if gitObjectKey("tree", body, isSha1Key(oid)).digest != oid or
     not parseGitTreeBody(body, parsed, err, isSha1Key(oid)) or
     not store.validateParsedGitGraphClosureP2(gokTree, parsed, default(Digest256), @[], err):
    return false
  let existed = oid in store.gitObjects256 and store.gitObjects256[oid].lifecycle != olcReclaimed
  discard store.registerDirectGitObject256(gokTree, oid, body, parsed, default(Digest256), @[])
  if not existed:
    store.gitObjects256.edit(oid).isTreeRecipe = true
    store.gitObjects256.edit(oid).contentLoaded = false
    store.gitObjects256.edit(oid).rawContent = @[]
  true

proc registerGhostHistoricalGitPostForUnlinkedSeg*(store: RoCaosStore,
                                                   kind: GitObjectKind,
                                                   oid256: Digest256,
                                                   uncompressedLen: int,
                                                   treeEntries: seq[GitTreeEntry] = @[],
                                                   commitTreeOid: Digest256 = default(Digest256),
                                                   commitParents: seq[Digest256] = @[]) =
  ## Used strictly during byte-0 WAL replay for an early `walPostGitObject256` record whose
  ## backing segment was later Stage-2 reclaimed and physically unlinked. Preserves full
  ## `tree` / `commit` graph edges and `P5` child revivals across historical GC epochs!
  case kind
  of gokTree:
    for te in treeEntries:
      if te.childOid in store.gitObjects256 and
         store.gitObjects256[te.childOid].lifecycle != olcReclaimed:
        discard store.reviveGitObjectClosure(te.childOid)
  of gokCommit:
    discard store.reviveGitObjectClosure(commitTreeOid)
    let parentBudget =
      if store.commitHorizonDepth > 0: store.commitHorizonDepth - 1 else: -1
    for p in commitParents:
      discard store.reviveGitObjectClosure(p, parentBudget)
  of gokBlob:
    discard

  if kind == gokBlob:
    if oid256 notin store.packBlobs or store.packBlobs[oid256].lifecycle == olcReclaimed:
      let pBytes = packEntryFramingOverhead(uncompressedLen, isRefDelta = false) + uncompressedLen
      store.packBlobs[oid256] = PackBlobRecord(
        gitBlobOid: oid256,
        lifecycle: olcLive,
        refCount: 0,
        createdEpoch: store.currentEpoch,
        tombstonedEpoch: -1,
        lastTouchedEpoch: store.currentEpoch,
        chainDepth: 0,
        uncompressedLen: uncompressedLen,
        storedInCellSlabs: false,
        packSlabEntryBytes: pBytes,
        payloadLoaded: false,
        kind: pskFullBaseBlob
      )
      inc store.stats.packSlabEntriesAppended
      store.stats.packSlabBytesAppended += pBytes
      store.stats.packSlabLiveBytes += pBytes
    else:
      discard store.reviveGitObjectClosure(oid256)
    store.syncBlobToGitObjects256(oid256, uncompressedLen)
  else:
    if oid256 in store.gitObjects256 and store.gitObjects256[oid256].lifecycle != olcReclaimed:
      discard store.reviveGitObjectClosure(oid256)
    else:
      store.gitObjects256[oid256] = GitObject256Record(
        oid256: oid256,
        kind: kind,
        lifecycle: olcLive,
        createdEpoch: store.currentEpoch,
        tombstonedEpoch: -1,
        lastTouchedEpoch: store.currentEpoch,
        uncompressedLen: uncompressedLen,
        backedByPackBlobs: false,
        contentLoaded: false,
        treeEntries: treeEntries,
        commitTreeOid: commitTreeOid,
        commitParents: commitParents
      )

proc applyGhostHistoricalBulkPutForUnlinkedSeg*(store: RoCaosStore,
                                                handleId, path: string,
                                                headPtr: RoCaosCell,
                                                blobOid, payloadDigest: Digest256,
                                                uncompressedLen: int,
                                                isDelta: bool,
                                                baseBlobOid: Digest256,
                                                deltaPayloadLen: int,
                                                argCoords: ArgTreeCoords5,
                                                hlcTick: uint64,
                                                claimedReducer: MergeReducerKind,
                                                checkClaimedReducer: bool,
                                                expectedParentC: CanonicalC32,
                                                hasExpectedParent: bool): ApplyResult =
  ## Replays an early `wpskBulkOrPackDelta` write whose backing slab segment was later
  ## Stage-2 reclaimed and physically unlinked, preserving exact `LiquidRing16`,
  ## `SolidSisRing1024`, and cascading GC invariants across intermediate epochs.
  if handleId notin store.handles:
    return ApplyResult(ok: false, err: "Unknown handle")
  let h = store.handles[handleId]
  if checkClaimedReducer and claimedReducer != h.pinnedReducer:
    inc store.stats.reducerHijacksRejected
    return ApplyResult(ok: false, err: "Reducer hijack rejected")
  let headC = canonicalC(headPtr)
  var targetPath = path
  case h.pinnedReducer
  of mrAppendLog:
    targetPath = "log:" & $h.nextLogSeq
    inc h.nextLogSeq
  of mrLwwRegister:
    if path in h.entries:
      let cur = h.entries[path]
      if hlcTick < cur.hlcTick or
         (hlcTick == cur.hlcTick and lexLess(headC, cur.canonical)) or
         (hlcTick == cur.hlcTick and headC == cur.canonical and cellToString(headPtr) <= cellToString(cur.cell)):
        return ApplyResult(ok: true, appliedCell: cur.cell)
  of mrArgTreeCurry:
    discard
  of mrStrict3Way:
    if h.hasHeadCommit and (not hasExpectedParent or expectedParentC != h.headCommitC):
      return store.emitStrict3WayConflictCell(h, headC, path)

  let (headDedup, _) = store.retainCanonicalObject(headC, @[headPtr], @(blobOid))
  var blobDedup = false
  if blobOid in store.packBlobs and store.packBlobs[blobOid].lifecycle != olcReclaimed:
    store.retainExistingPackBlobRef(blobOid)
    blobDedup = true
  elif isDelta and baseBlobOid in store.packBlobs and store.packBlobs[baseBlobOid].lifecycle != olcReclaimed:
    let pBytes = packEntryFramingOverhead(deltaPayloadLen, isRefDelta = true) + deltaPayloadLen
    store.retainExistingPackBlobRef(baseBlobOid)
    let baseRec = store.packBlobs[baseBlobOid]
    var pinCell = false
    var pinnedC: CanonicalC32
    if baseRec.storedInCellSlabs:
      for cc in baseRec.carrierCells:
        if cc in store.objects and store.objects[cc].lifecycle != olcReclaimed:
          store.retainExistingCellPin(cc)
          pinCell = true
          pinnedC = cc
          break
    store.packBlobs[blobOid] = PackBlobRecord(
      gitBlobOid: blobOid,
      lifecycle: olcLive,
      refCount: 1,
      createdEpoch: store.currentEpoch,
      tombstonedEpoch: -1,
      lastTouchedEpoch: store.currentEpoch,
      chainDepth: baseRec.chainDepth + 1,
      uncompressedLen: uncompressedLen,
      storedInCellSlabs: false,
      packSlabEntryBytes: pBytes,
      payloadLoaded: false,
      kind: pskGitDelta,
      baseBlobOid: baseBlobOid,
      hasPinnedBaseCell: pinCell,
      pinnedBaseCellC: pinnedC
    )
    store.syncBlobToGitObjects256(blobOid, uncompressedLen)
    inc store.stats.packSlabEntriesAppended
    store.stats.packSlabBytesAppended += pBytes
    store.stats.packSlabLiveBytes += pBytes
    inc store.stats.packSlabGitDeltasApplied
  else:
    let pBytes = packEntryFramingOverhead(uncompressedLen, isRefDelta = false) + uncompressedLen
    store.packBlobs[blobOid] = PackBlobRecord(
      gitBlobOid: blobOid,
      lifecycle: olcLive,
      refCount: 1,
      createdEpoch: store.currentEpoch,
      tombstonedEpoch: -1,
      lastTouchedEpoch: store.currentEpoch,
      chainDepth: 0,
      uncompressedLen: uncompressedLen,
      storedInCellSlabs: false,
      packSlabEntryBytes: pBytes,
      payloadLoaded: false,
      kind: pskFullBaseBlob
    )
    store.syncBlobToGitObjects256(blobOid, uncompressedLen)
    inc store.stats.packSlabEntriesAppended
    store.stats.packSlabBytesAppended += pBytes
    store.stats.packSlabLiveBytes += pBytes

  store.recordHandleMapPut(h, targetPath, argCoords, headPtr, headC,
                           true, blobOid, payloadDigest, hlcTick)
  if h.pinnedReducer == mrAppendLog:
    h.logSl2 = sl2Mul(h.logSl2, sl2FromBytes(headC))
  elif h.pinnedReducer == mrArgTreeCurry:
    rebuildFlatArgCells(h)
  h.headCommitC = headC
  h.hasHeadCommit = true
  ApplyResult(
    ok: true,
    dedupHit: (headDedup or blobDedup),
    usedGitDelta: isDelta,
    wireCells: @[headPtr],
    appliedCell: headPtr
  )

proc replayRecordedConflict*(store: RoCaosStore, handleId: string, cell: RoCaosCell): bool =
  ## WAL replay of a write that `mrStrict3Way` refused.
  if handleId notin store.handles:
    return false
  let h = store.handles[handleId]
  let info = inspectCell(cell)
  if h.pinnedReducer != mrStrict3Way or not info.integrityOk or info.kind != ckMergeConflict:
    return false
  h.conflictCells.add(cell)
  store.appendCellsToSlab([cell])
  inc store.stats.conflictsEmitted
  true

proc applyGhostHistoricalUvDeltaForUnlinkedBase*(store: RoCaosStore,
                                                 handleId, path: string,
                                                 commit: UnpackedCommit,
                                                 deltaBaseOid, targetGitBlobOid, payloadDigest: Digest256,
                                                 uncompressedLen: int,
                                                 hlcTick: uint64,
                                                 claimedReducer: MergeReducerKind,
                                                 checkClaimedReducer: bool,
                                                 expectedParentC: CanonicalC32,
                                                 hasExpectedParent: bool,
                                                 ingressSrcIpv6: OverlayIPv6,
                                                 sealIngressIpv6: bool): ApplyResult =
  ## Replays a `uvDeltaPut` cell commit whose historical base blob lived in an early segment
  ## that was later Stage-2 reclaimed and physically unlinked.
  if handleId notin store.handles or deltaBaseOid notin store.packBlobs:
    return ApplyResult(ok: false, err: "Unknown handle or base")
  let h = store.handles[handleId]
  if checkClaimedReducer and claimedReducer != h.pinnedReducer:
    inc store.stats.reducerHijacksRejected
    return ApplyResult(ok: false, err: "Reducer hijack rejected")
  var dBase: Digest256
  var gitDeltaBytes: seq[byte]
  if not decodeGitRefDeltaPayload(commit.payload, dBase, gitDeltaBytes) or dBase != deltaBaseOid:
    return ApplyResult(ok: false, err: "Invalid uvDeltaPut payload")
  var headCell = commit.headCell
  var rawCells = commit.rawCells
  if sealIngressIpv6 and commit.headInfo.kind == ckHeadPointer:
    headCell = rehomeCellIpv6(headCell, ingressSrcIpv6, commit.headInfo.routeFlags)
    rawCells[0] = headCell
  let c = canonicalC(headCell)
  var targetPath = path
  case h.pinnedReducer
  of mrAppendLog:
    targetPath = "log:" & $h.nextLogSeq
    inc h.nextLogSeq
  of mrLwwRegister:
    if path in h.entries:
      let cur = h.entries[path]
      if hlcTick < cur.hlcTick or
         (hlcTick == cur.hlcTick and lexLess(c, cur.canonical)) or
         (hlcTick == cur.hlcTick and c == cur.canonical and cellToString(headCell) <= cellToString(cur.cell)):
        return ApplyResult(ok: true, appliedCell: cur.cell)
  of mrArgTreeCurry:
    discard
  of mrStrict3Way:
    if h.hasHeadCommit and (not hasExpectedParent or expectedParentC != h.headCommitC):
      return store.emitStrict3WayConflictCell(h, c, path)

  let (cellDedup, _) = store.retainCanonicalObject(c, rawCells, commit.payload)
  let blobDedup = store.retainDeltaPackBlob(targetGitBlobOid, deltaBaseOid, gitDeltaBytes,
                                            uncompressedLen, storedInCellSlabs = true, carrierC = c)
  var brec = store.packBlobs[targetGitBlobOid]
  brec.payloadLoaded = false
  store.packBlobs[targetGitBlobOid] = brec
  inc store.stats.singlePacketGitDeltasApplied
  store.recordHandleMapPut(h, targetPath, commit.headInfo.argPath, headCell, c,
                           true, targetGitBlobOid, payloadDigest, hlcTick)
  if h.pinnedReducer == mrAppendLog:
    h.logSl2 = sl2Mul(h.logSl2, sl2FromBytes(c))
  elif h.pinnedReducer == mrArgTreeCurry:
    rebuildFlatArgCells(h)
  h.headCommitC = c
  h.hasHeadCommit = true
  ApplyResult(
    ok: true,
    dedupHit: (cellDedup or blobDedup),
    usedGitDelta: true,
    wireCells: rawCells,
    appliedCell: headCell
  )

proc collectReachablePinnedMountSnapshots*(store: RoCaosStore,
                                           includeLiveFrozenWorkspaces: bool = false): HashSet[Digest256] =
  var stack: seq[Digest256]
  for _, ws in store.workspaces:
    if ws == nil or ws.state == nil:
      continue
    if includeLiveFrozenWorkspaces and ws.state.frozen:
      let sid = if ws.state.stepIdValid: ws.state.cachedStepId else: ltHashStepId(ws.state.ltHash)
      if sid in store.pinnedMountSnapshots:
        stack.add(sid)
    for _, mVal in ws.state.mounts:
      stack.add(mVal.childStepId)
  while stack.len > 0:
    let sid = stack.pop()
    if sid in result:
      continue
    result.incl(sid)
    if sid in store.pinnedMountSnapshots:
      let snap = store.pinnedMountSnapshots[sid]
      for _, mVal in snap.mounts:
        if mVal.childStepId notin result:
          stack.add(mVal.childStepId)

proc pruneUnreachablePinnedMountSnapshots*(store: RoCaosStore) =
  let keep = store.collectReachablePinnedMountSnapshots(includeLiveFrozenWorkspaces = true)
  var stale: seq[Digest256]
  for sid in store.pinnedMountSnapshots.keys:
    if sid notin keep:
      stale.add(sid)
  for sid in stale:
    store.pinnedMountSnapshots.del(sid)

proc collectReachableGitClosure(store: RoCaosStore): tuple[
    gitOids: HashSet[Digest256], carrierCells: HashSet[CanonicalC32]] =
  var stack: seq[Digest256]
  let horizon = store.commitHorizonDepth
  if horizon <= 0:
    for _, targetOid in store.gitRefs256:
      stack.add(targetOid)
  else:
    # History is decided here, once: the closure loop below then follows no parent edge.
    proc liveParents(oid: Digest256): seq[Digest256] =
      if oid in store.gitObjects256:
        let grec = store.gitObjects256[oid]
        if grec.kind == gokCommit and grec.lifecycle != olcReclaimed:
          return grec.commitParents
    var bounded, full: seq[Digest256]
    for refName, targetOid in store.gitRefs256:
      case commitRefClass(refName)
      of crcBounded: bounded.add(targetOid)
      of crcExact: stack.add(targetOid)
      of crcFull: full.add(targetOid)
    var seen = initHashSet[Digest256]()
    while full.len > 0:
      let oid = full.pop()
      if oid notin seen:
        seen.incl(oid)
        stack.add(oid)
        full.add(liveParents(oid))
    var level = bounded
    var near = initHashSet[Digest256]()
    for depth in 0 .. horizon:
      var next: seq[Digest256]
      for oid in level:
        if oid notin near:
          near.incl(oid)
          stack.add(oid)
          if depth < horizon:
            next.add(liveParents(oid))
      if next.len == 0:
        break
      level = next
  for _, h in store.handles:
    for _, ent in h.entries:
      if ent.hasGitBlob:
        stack.add(ent.gitBlobOid)
  for _, ws in store.workspaces:
    if ws != nil and ws.state != nil:
      for _, leaf in ws.state.leaves:
        if leaf.mode != "160000" or leaf.oid in store.gitObjects256:
          stack.add(leaf.oid)
  let reachableMountSnaps = store.collectReachablePinnedMountSnapshots()
  for sid in reachableMountSnaps:
    if sid in store.pinnedMountSnapshots:
      for _, leaf in store.pinnedMountSnapshots[sid].leaves:
        if leaf.mode != "160000" or leaf.oid in store.gitObjects256:
          stack.add(leaf.oid)

  while stack.len > 0:
    let oid = stack.pop()
    if oid in result.gitOids:
      continue
    result.gitOids.incl(oid)

    if oid in store.packBlobs and store.packBlobs[oid].lifecycle != olcReclaimed:
      let brec = store.packBlobs[oid]
      if brec.storedInCellSlabs:
        for cc in brec.carrierCells:
          result.carrierCells.incl(cc)
      if brec.kind == pskGitDelta:
        stack.add(brec.baseBlobOid)

    if oid in store.gitObjects256 and store.gitObjects256[oid].lifecycle != olcReclaimed:
      let grec = store.gitObjects256[oid]
      case grec.kind
      of gokBlob:
        discard
      of gokTree:
        for te in grec.treeEntries:
          if te.childOid in store.gitObjects256 and
             store.gitObjects256[te.childOid].lifecycle != olcReclaimed:
            stack.add(te.childOid)
      of gokCommit:
        stack.add(grec.commitTreeOid)
        if horizon <= 0:
          for p in grec.commitParents:
            stack.add(p)

proc sweepGcStage1Tombstone*(store: RoCaosStore): int =
  ## Stage 1 of two-stage EpochBand GC: walks `handles` AND `gitRefs256` (`commit -> tree + parents
  ## -> subtrees + blobs + 160000 gitlinks`) and moves unreachable `olcLive` records to
  ## `olcTombstoned` (holding base-blob pins intact for atomic `P5` revival!).
  let (reachableGit, reachableCarriers) = store.collectReachableGitClosure()

  var cellKeys: seq[CanonicalC32]
  for k in store.objects.keys: cellKeys.add(k)
  for k in cellKeys:
    var rec = store.objects[k]
    if rec.lifecycle == olcLive and rec.refCount == 0 and k notin reachableCarriers:
      rec.lifecycle = olcTombstoned
      rec.tombstonedEpoch = store.currentEpoch
      store.objects[k] = rec
      inc store.stats.tombstonedObjects
      inc result

  var blobKeys: seq[Digest256]
  for k in store.packBlobs.keys: blobKeys.add(k)
  for k in blobKeys:
    var brec = store.packBlobs[k]
    if brec.lifecycle == olcLive and brec.refCount == 0 and k notin reachableGit:
      brec.lifecycle = olcTombstoned
      brec.tombstonedEpoch = store.currentEpoch
      store.packBlobs[k] = brec
      if k in store.gitObjects256:
        var grec = store.gitObjects256[k]
        grec.lifecycle = olcTombstoned
        grec.tombstonedEpoch = store.currentEpoch
        store.gitObjects256[k] = grec
      inc store.stats.tombstonedObjects
      inc result

  var gitKeys: seq[Digest256]
  for k in store.gitObjects256.keys: gitKeys.add(k)
  for k in gitKeys:
    let probe = store.gitObjects256.peek(k)
    if probe.kind != gokBlob and probe.lifecycle == olcLive and k notin reachableGit:
      var grec = store.gitObjects256[k]
      grec.lifecycle = olcTombstoned
      grec.tombstonedEpoch = store.currentEpoch
      store.gitObjects256[k] = grec
      inc store.stats.tombstonedObjects
      inc result

proc sweepGcStage2Reclaim*(store: RoCaosStore): int =
  ## Stage 2 of two-stage EpochBand GC: reclaims `olcTombstoned` objects whose grace window
  ## (`currentEpoch - max(tombstonedEpoch, lastTouchedEpoch) >= graceEpochs`) has elapsed,
  ## preserving transitive closure of any surviving `olcLive` or non-expired `olcTombstoned` object!
  let (reachableGit, reachableCarriers) = store.collectReachableGitClosure()

  # Transitively protect every `olcLive` or non-expired `olcTombstoned` Git object and its closure
  # so a non-expired recoverable tree/commit/delta NEVER loses a child, parent, gitlink, or base!
  var protectedGit = reachableGit
  var protectedCarriers = reachableCarriers
  var protectStack: seq[Digest256]
  for oid, grec in store.gitObjects256:
    if grec.lifecycle == olcLive:
      protectStack.add(oid)
    elif grec.lifecycle == olcTombstoned:
      let inactiveStart = max(grec.tombstonedEpoch, grec.lastTouchedEpoch)
      if (store.currentEpoch - inactiveStart) < store.graceEpochs:
        protectStack.add(oid)
  for oid, brec in store.packBlobs:
    if brec.lifecycle == olcLive:
      protectStack.add(oid)
    elif brec.lifecycle == olcTombstoned:
      let inactiveStart = max(brec.tombstonedEpoch, brec.lastTouchedEpoch)
      if (store.currentEpoch - inactiveStart) < store.graceEpochs:
        protectStack.add(oid)

  while protectStack.len > 0:
    let oid = protectStack.pop()
    if oid in protectedGit:
      # Still inspect children if added via reachableGit seed? `reachableGit` already expanded!
      discard
    else:
      protectedGit.incl(oid)
    if oid in store.packBlobs and store.packBlobs[oid].lifecycle != olcReclaimed:
      let brec = store.packBlobs[oid]
      if brec.storedInCellSlabs:
        for cc in brec.carrierCells:
          protectedCarriers.incl(cc)
      if brec.kind == pskGitDelta and brec.baseBlobOid notin protectedGit:
        protectStack.add(brec.baseBlobOid)
    if oid in store.gitObjects256 and store.gitObjects256[oid].lifecycle != olcReclaimed:
      let grec = store.gitObjects256[oid]
      case grec.kind
      of gokBlob: discard
      of gokTree:
        for te in grec.treeEntries:
          if te.childOid notin protectedGit and te.childOid in store.gitObjects256:
            protectStack.add(te.childOid)
      of gokCommit:
        if grec.commitTreeOid notin protectedGit:
          protectStack.add(grec.commitTreeOid)
        # With a horizon, history within it is already in `reachableGit`. Protecting parents
        # from here would let each newly dropped commit keep the whole chain behind it.
        if store.commitHorizonDepth <= 0:
          for p in grec.commitParents:
            if p notin protectedGit:
              protectStack.add(p)

  # Reclaim expired non-blob Git objects (`tree`, `commit`) first
  var gitKeys: seq[Digest256]
  for k in store.gitObjects256.keys: gitKeys.add(k)
  for k in gitKeys:
    let probe = store.gitObjects256.peek(k)
    if probe.kind != gokBlob and probe.lifecycle == olcTombstoned and k notin protectedGit:
      var grec = store.gitObjects256[k]
      let inactiveStart = max(grec.tombstonedEpoch, grec.lastTouchedEpoch)
      if (store.currentEpoch - inactiveStart) >= store.graceEpochs:
        grec.lifecycle = olcReclaimed
        grec.rawContent = @[]
        grec.treeEntries = @[]
        grec.commitParents = @[]
        grec.contentLoaded = false
        store.gitObjects256[k] = grec
        dec store.stats.tombstonedObjects
        inc store.stats.reclaimedObjects
        inc result

  # Reclaim expired pack blobs (releasing delta-base pins only on actual Stage-2 reclamation)
  var blobKeys: seq[Digest256]
  for k in store.packBlobs.keys: blobKeys.add(k)
  for k in blobKeys:
    var brec = store.packBlobs[k]
    let inactiveStart = max(brec.tombstonedEpoch, brec.lastTouchedEpoch)
    if brec.lifecycle == olcTombstoned and brec.refCount == 0 and k notin protectedGit and
       (store.currentEpoch - inactiveStart) >= store.graceEpochs:
      if brec.kind == pskGitDelta:
        store.releasePackBlobRef(brec.baseBlobOid)
        if brec.hasPinnedBaseCell:
          store.releaseCanonicalRef(brec.pinnedBaseCellC)
      if brec.packSlabEntryBytes > 0:
        store.stats.packSlabLiveBytes -= brec.packSlabEntryBytes
      brec.lifecycle = olcReclaimed
      brec.carrierCells = @[]
      brec.payloadLoaded = false
      if brec.kind == pskFullBaseBlob:
        brec.rawBlob = @[]
      else:
        brec.deltaBytes = @[]
      store.packBlobs[k] = brec
      if k in store.gitObjects256:
        var grec = store.gitObjects256[k]
        grec.lifecycle = olcReclaimed
        grec.contentLoaded = false
        store.gitObjects256[k] = grec
      dec store.stats.tombstonedObjects
      inc store.stats.reclaimedObjects
      inc result

  # Reclaim expired cell records (after delta `pinnedBaseCellC` releases above!)
  var cellKeys: seq[CanonicalC32]
  for k in store.objects.keys: cellKeys.add(k)
  for k in cellKeys:
    var rec = store.objects[k]
    if rec.lifecycle == olcTombstoned and rec.refCount == 0 and k notin protectedCarriers and
       (store.currentEpoch - rec.tombstonedEpoch) >= store.graceEpochs:
      rec.lifecycle = olcReclaimed
      rec.rawCells = @[]
      rec.invariantBytes = @[]
      rec.cellsLoaded = false
      store.objects[k] = rec
      dec store.stats.tombstonedObjects
      inc store.stats.reclaimedObjects
      inc result

  if store.commitHorizonDepth > 0:
    # Bounded disk: forget reclaimed ids, or the index grows with every step ever taken.
    var gone: seq[Digest256]
    for k, grec in store.gitObjects256:
      if grec.lifecycle == olcReclaimed: gone.add(k)
    for k in gone: store.gitObjects256.del(k)
    gone.setLen(0)
    for k, brec in store.packBlobs:
      if brec.lifecycle == olcReclaimed: gone.add(k)
    for k in gone: store.packBlobs.del(k)

  store.pruneUnreachablePinnedMountSnapshots()

# ---------------------------------------------------------------------------
# 3. On-Demand Git `tree` & Precomputed-Delta `.pack` v2 Edge Export
# ---------------------------------------------------------------------------

type GitDirNode = ref object
  files: Table[string, Digest256]
  subdirs: Table[string, GitDirNode]

func newGitDirNode(): GitDirNode =
  new(result)
  result.files = initTable[string, Digest256]()
  result.subdirs = initTable[string, GitDirNode]()

func gitTreeSortKey(name: string, isDir: bool): string {.inline.} =
  if isDir: name & "/" else: name

proc serializeGitDirRec(node: GitDirNode,
                        treeObjects: var Table[Digest256, seq[byte]]): Digest256 =
  type ChildItem = tuple[sortKey, name: string, isDir: bool, digest: Digest256]
  var items: seq[ChildItem]
  for fname, fdig in node.files:
    items.add((gitTreeSortKey(fname, false), fname, false, fdig))
  for dname, sub in node.subdirs:
    let subDig = serializeGitDirRec(sub, treeObjects)
    items.add((gitTreeSortKey(dname, true), dname, true, subDig))

  items.sort(proc(a, b: ChildItem): int = cmp(a.sortKey, b.sortKey))

  var body: seq[byte]
  for it in items:
    let modeOct = if it.isDir: "40000" else: "100644"
    let prefix = modeOct & " " & it.name & "\x00"
    for ch in prefix: body.add(byte(ord(ch)))
    for b in it.digest: body.add(b)

  let (dig, rawObj) = gitObjectDigest("tree", body)
  treeObjects[dig] = rawObj
  dig

func splitCleanGitPath(rawPath: string): seq[string] =
  for seg in rawPath.strip(chars = {'/'}).split('/'):
    if seg.len > 0:
      result.add(seg)

func materializeGitTreeFromEntries*(entries: Table[string, seq[byte]]): MaterializedGitExport =
  result.treeObjects = initTable[Digest256, seq[byte]]()
  result.blobObjects = initTable[Digest256, seq[byte]]()
  let root = newGitDirNode()

  for rawPath, payload in entries:
    let parts = splitCleanGitPath(rawPath)
    if parts.len == 0:
      continue
    let (blobDig, blobObj) = gitObjectDigest("blob", payload)
    result.blobObjects[blobDig] = blobObj

    var cur = root
    for i in 0 ..< parts.high:
      let seg = parts[i]
      if seg notin cur.subdirs:
        cur.subdirs[seg] = newGitDirNode()
      cur = cur.subdirs[seg]
    cur.files[parts[^1]] = blobDig

  result.rootTreeDigest = serializeGitDirRec(root, result.treeObjects)

proc materializeGitTreeForHandle*(store: RoCaosStore, handleId: string): MaterializedGitExport =
  let h = store.handles[handleId]
  var flat = initTable[string, seq[byte]]()
  for path, ent in h.entries:
    if ent.hasGitBlob:
      var bytes: seq[byte]
      let ok = store.resolveGitBlobBytes(ent.gitBlobOid, bytes)
      doAssert ok, "Failed to resolve Git blob bytes for handle path: " & path
      flat[path] = bytes
  materializeGitTreeFromEntries(flat)

proc emitPackBlobChainRec(store: RoCaosStore, oid: Digest256,
                          emittedIdx: var Table[Digest256, int],
                          packInputs: var seq[GitPackInputEntry]) =
  if oid in emittedIdx:
    return
  var coldBlob: seq[byte]
  if oid notin store.packBlobs.hot:
    doAssert store.resolveGitBlobBytes(oid, coldBlob), "Failed to load pack blob for Git PACK v2 export"
  else:
    doAssert store.ensurePackBlobLoaded(oid), "Failed to load pack blob for Git PACK v2 export"
  let rec = store.packBlobs[oid]
  doAssert rec.lifecycle != olcReclaimed
  case rec.kind
  of pskFullBaseBlob:
    emittedIdx[oid] = packInputs.len
    packInputs.add(GitPackInputEntry(
      kind: gpikRawObject,
      objType: GitObjBlob,
      rawBody: (if oid in store.packBlobs.hot: rec.rawBlob else: coldBlob)
    ))
  of pskGitDelta:
    store.emitPackBlobChainRec(rec.baseBlobOid, emittedIdx, packInputs)
    let baseIdx = emittedIdx[rec.baseBlobOid]
    emittedIdx[oid] = packInputs.len
    # Emit compact in-pack `OBJ_OFS_DELTA` reusing our stored precomputed Git delta bytecode verbatim!
    packInputs.add(GitPackInputEntry(
      kind: gpikOfsDelta,
      baseEntryIndex: baseIdx,
      ofsDeltaBytes: rec.deltaBytes
    ))

proc exportHandleAsGitPackV2*(store: RoCaosStore, handleId: string): tuple[rootTreeOid: Digest256, packBytes: seq[byte]] =
  ## Streams a handle's live closure—reusing precomputed Git delta bytecodes directly from
  ## `store.packBlobs` as `OBJ_OFS_DELTA` entries without recomputing deltas—into a standard
  ## SHA-256 Git `.pack` v2 binary accepted by `git index-pack --strict`!
  let h = store.handles[handleId]
  var packInputs: seq[GitPackInputEntry]
  var emittedIdx = initTable[Digest256, int]()

  let rootNode = newGitDirNode()
  for rawPath, ent in h.entries:
    if not ent.hasGitBlob:
      continue
    let parts = splitCleanGitPath(rawPath)
    if parts.len == 0:
      continue
    store.emitPackBlobChainRec(ent.gitBlobOid, emittedIdx, packInputs)
    var cur = rootNode
    for i in 0 ..< parts.high:
      let seg = parts[i]
      if seg notin cur.subdirs:
        cur.subdirs[seg] = newGitDirNode()
      cur = cur.subdirs[seg]
    cur.files[parts[^1]] = ent.gitBlobOid

  var treeRawObjects = initTable[Digest256, seq[byte]]()
  let rootOid = serializeGitDirRec(rootNode, treeRawObjects)

  # Strip `"tree <len>\0"` header when packing `OBJ_TREE` into PACK v2!
  var emittedTrees = initHashSet[Digest256]()
  for tOid, fullGitObj in treeRawObjects:
    if tOid notin emittedTrees:
      emittedTrees.incl(tOid)
      var nulIdx = 0
      while nulIdx < fullGitObj.len and fullGitObj[nulIdx] != 0'u8:
        inc nulIdx
      let rawTreeBody =
        if nulIdx + 1 < fullGitObj.len:
          fullGitObj[(nulIdx + 1) .. ^1]
        else:
          @[]
      packInputs.add(GitPackInputEntry(
        kind: gpikRawObject,
        objType: GitObjTree,
        rawBody: rawTreeBody
      ))

  (rootOid, buildGitPackV2Sha256(packInputs))

proc gitClosurePackInputs(store: RoCaosStore,
                          roots: seq[Digest256]): seq[GitPackInputEntry] =
  var packInputs: seq[GitPackInputEntry]
  var emittedIdx = initTable[Digest256, int]()
  var stack = roots
  while stack.len > 0:
    let oid = stack.pop()
    if oid in emittedIdx or oid notin store.gitObjects256:
      continue
    let grec = store.gitObjects256[oid]
    if grec.lifecycle == olcReclaimed:
      continue
    case grec.kind
    of gokBlob:
      store.emitPackBlobChainRec(oid, emittedIdx, packInputs)
    of gokTree:
      var coldBody: seq[byte]
      if oid notin store.gitObjects256.hot:
        doAssert store.gitObjectBody(oid, coldBody)
      else:
        doAssert store.ensureGitObjectContentLoaded(oid)
      emittedIdx[oid] = packInputs.len
      packInputs.add(GitPackInputEntry(
        kind: gpikRawObject,
        objType: GitObjTree,
        rawBody: (if grec.isTreeRecipe: serializeTreeRecipe(grec.treeEntries, isSha1Key(oid))
                  elif oid notin store.gitObjects256.hot: coldBody
                  else: store.gitObjects256[oid].rawContent)
      ))
      for te in grec.treeEntries:
        if te.childOid in store.gitObjects256 and
           store.gitObjects256[te.childOid].lifecycle != olcReclaimed:
          stack.add(te.childOid)
    of gokCommit:
      var coldBody: seq[byte]
      if oid notin store.gitObjects256.hot:
        doAssert store.gitObjectBody(oid, coldBody)
      else:
        doAssert store.ensureGitObjectContentLoaded(oid)
      emittedIdx[oid] = packInputs.len
      packInputs.add(GitPackInputEntry(
        kind: gpikRawObject,
        objType: GitObjCommit,
        rawBody: (if grec.isTreeRecipe: serializeTreeRecipe(grec.treeEntries, isSha1Key(oid))
                  elif oid notin store.gitObjects256.hot: coldBody
                  else: store.gitObjects256[oid].rawContent)
      ))
      stack.add(grec.commitTreeOid)
      for p in grec.commitParents:
        if store.followsParent(p):
          stack.add(p)
  packInputs

proc exportGitObjectsClosureAsPackV2*(store: RoCaosStore,
                                      rootOids: openArray[Digest256]): seq[byte] =
  ## Exports the reachable `commit -> tree + parents -> subtrees + blobs + stored 160000 gitlinks`
  ## closure from `rootOids` (reusing precomputed `OBJ_OFS_DELTA` chains for blobs) into a standard
  ## SHA-256 Git `.pack` v2 binary verifiable by `/usr/bin/git index-pack --strict` & `git fsck --full`.
  ## SHA-1 namespace roots are skipped.
  var roots: seq[Digest256]
  for r in rootOids:
    if not isSha1Key(r):
      roots.add(r)
  buildGitPackV2Sha256(store.gitClosurePackInputs(roots))

proc exportGitObjectsClosureAsPackV2Sha1*(store: RoCaosStore,
                                          rootOids: openArray[Digest160]): seq[byte] =
  ## SHA-1 counterpart, for `git --object-format=sha1 index-pack --strict`.
  var roots: seq[Digest256]
  for r in rootOids:
    roots.add(widenOid160(r))
  buildGitPackV2Sha1(store.gitClosurePackInputs(roots))

# ---------------------------------------------------------------------------
# 4. Historical tree-free ArgTree checkpoints: immutable, hash-consed entry recipes
# ---------------------------------------------------------------------------

type
  GitTreeLeaf* = object
    path*: string
    mode*: string ## 100644, 100755, 120000, 160000 (directories are derived)
    oid*: Digest256 ## Namespace must match the checkpoint; use widenOid160 for SHA-1.
  PlannedTreeRecipe* = object
    oid*: Digest256
    dir*: string ## Directory the tree was first seen at (`""` = root)
    entries*: seq[GitTreeEntry]
  TreeRecipePlan* = object
    ok*: bool
    err*: string
    root*: Digest256
    recipes*: seq[PlannedTreeRecipe] ## Children before parents, in deterministic order.
  RecipeDir = ref object
    leaves: Table[string, GitTreeEntry]
    dirs: Table[string, RecipeDir]

proc planTreeRecipes*(leaves: openArray[GitTreeLeaf], sha1: bool): TreeRecipePlan =
  ## Pure preflight: reject aliases/file-directory conflicts before the first persistent write.
  let root = RecipeDir()
  for leaf in leaves:
    let path = leaf.path
    if path.len == 0 or path.len > 65535 or path[0] == '/' or path[^1] == '/' or
       '\0' in path or leaf.mode notin ["100644", "100755", "120000", "160000"] or
       isSha1Key(leaf.oid) != sha1:
      return TreeRecipePlan(err: "Invalid checkpoint leaf path, mode or hash namespace")
    let parts = path.split('/')
    if parts.len > MaxCheckpointPathDepth:
      return TreeRecipePlan(err: "Checkpoint path is nested too deeply")
    var dir = root
    for i, name in parts:
      if name.len == 0 or name in [".", ".."] or name.toLowerAscii == ".git":
        return TreeRecipePlan(err: "Invalid checkpoint path component")
      if i == parts.high:
        if name in dir.leaves or name in dir.dirs:
          return TreeRecipePlan(err: "Duplicate checkpoint path or file/directory conflict")
        dir.leaves[name] = GitTreeEntry(mode: leaf.mode, name: name, childOid: leaf.oid)
      else:
        if name in dir.leaves:
          return TreeRecipePlan(err: "Checkpoint file/directory conflict")
        if name notin dir.dirs: dir.dirs[name] = RecipeDir()
        dir = dir.dirs[name]
  var recipes: seq[PlannedTreeRecipe]
  var seen = initHashSet[Digest256]()
  proc visit(dir: RecipeDir, at: string): Digest256 =
    var names: seq[string]
    for name in dir.dirs.keys: names.add(name)
    names.sort()
    var entries: seq[GitTreeEntry]
    for name in names:
      entries.add(GitTreeEntry(mode: "40000", name: name, childOid: visit(dir.dirs[name], at & name & "/")))
    for _, ent in dir.leaves: entries.add(ent)
    entries.sort(proc(a, b: GitTreeEntry): int = gitTreeEntryCmp(a.mode, a.name, b.mode, b.name))
    result = gitObjectKey("tree", serializeTreeRecipe(entries, sha1), sha1).digest
    if result notin seen:
      seen.incl(result)
      recipes.add(PlannedTreeRecipe(oid: result, dir: at, entries: entries))
  result.root = visit(root, "")
  result.recipes = recipes
  result.ok = true

# ---------------------------------------------------------------------------
# 5. First-Class `LtWorkspace` Handles, `O(1)` Sub-Handle Mounts, 3-Way Merge & Rateless IBLT
# ---------------------------------------------------------------------------

func isValidWorkspaceId*(id: string): bool {.inline.} =
  id.len >= 1 and id.len <= MaxWorkspaceIdBytes and ('\0' notin id)

func isValidLeafMode*(mode: string): bool {.inline.} =
  mode in ["100644", "100755", "120000", "160000"]

func newLtWorkspaceState*(sha1Namespace: bool): LtWorkspaceState =
  new(result)
  result.sha1Namespace = sha1Namespace
  result.frozen = false
  result.leaves = initTable[string, LtWorkspaceLeafVal]()
  result.mounts = initTable[string, LtWorkspaceMountVal]()
  result.dirChildCounts = initTable[string, int]()
  result.ltHash = ltHashZero()
  result.stepIdValid = false

proc stepId*(state: LtWorkspaceState): Digest256 {.inline.} =
  if not state.stepIdValid:
    state.cachedStepId = ltHashStepId(state.ltHash)
    state.stepIdValid = true
  state.cachedStepId

func cloneWorkspaceState*(src: LtWorkspaceState): LtWorkspaceState =
  new(result)
  result.sha1Namespace = src.sha1Namespace
  result.frozen = false
  result.leaves = src.leaves
  result.mounts = src.mounts
  result.dirChildCounts = src.dirChildCounts
  result.ltHash = src.ltHash
  result.cachedStepId = src.cachedStepId
  result.stepIdValid = src.stepIdValid
  if src.prefixCacheValid:
    result.cachedPrefix128 = src.cachedPrefix128
    result.prefixCacheValid = true

func leafSyncEntry(sha1: bool, path, mode: string, oid: Digest256): WorkspaceSyncEntry {.inline.} =
  WorkspaceSyncEntry(kind: wsekLeaf, sha1Namespace: sha1, mode: mode, path: path, targetId: oid)

func mountSyncEntry(sha1: bool, prefix: string, childStepId: Digest256): WorkspaceSyncEntry {.inline.} =
  WorkspaceSyncEntry(kind: wsekMount, sha1Namespace: sha1, mode: "", path: prefix, targetId: childStepId)

proc notePrefixEntry(state: LtWorkspaceState, entry: WorkspaceSyncEntry, sign: int32) {.inline.} =
  if state.prefixCacheValid:
    updateRatelessPrefix(state.cachedPrefix128, entry, sign)

proc ensureWritable*(ws: LtWorkspace) {.inline.} =
  if ws.state.frozen:
    ws.state = cloneWorkspaceState(ws.state)

func isStrictAncestorPrefix(anc, child: string): bool {.inline.} =
  child.len > anc.len and child[anc.len] == '/' and child.startsWith(anc)

proc addAncestorDirCounts*(state: LtWorkspaceState, canonicalPath: string) =
  for i in 0 ..< canonicalPath.len:
    if canonicalPath[i] == '/':
      let anc = canonicalPath[0 ..< i]
      state.dirChildCounts[anc] = state.dirChildCounts.getOrDefault(anc, 0) + 1

proc removeAncestorDirCounts*(state: LtWorkspaceState, canonicalPath: string) =
  for i in 0 ..< canonicalPath.len:
    if canonicalPath[i] == '/':
      let anc = canonicalPath[0 ..< i]
      let rem = state.dirChildCounts.getOrDefault(anc, 0) - 1
      if rem <= 0:
        state.dirChildCounts.del(anc)
      else:
        state.dirChildCounts[anc] = rem

func canPlaceLeafAt*(state: LtWorkspaceState, canonicalPath: string): bool =
  if canonicalPath in state.mounts or canonicalPath in state.dirChildCounts:
    return false
  for i in 0 ..< canonicalPath.len:
    if canonicalPath[i] == '/':
      let anc = canonicalPath[0 ..< i]
      if anc in state.leaves or anc in state.mounts:
        return false
  true

func canPlaceMountAt*(state: LtWorkspaceState, canonicalPrefix: string,
                      allowReplaceSameMount: bool = true): bool =
  if canonicalPrefix in state.leaves or canonicalPrefix in state.dirChildCounts:
    return false
  if (not allowReplaceSameMount) and canonicalPrefix in state.mounts:
    return false
  for i in 0 ..< canonicalPrefix.len:
    if canonicalPrefix[i] == '/':
      let anc = canonicalPrefix[0 ..< i]
      if anc in state.leaves or anc in state.mounts:
        return false
  true

proc computeMountedSubtreeDepth(store: RoCaosStore, state: LtWorkspaceState,
                                extraPinned: Table[Digest256, LtWorkspaceState],
                                memo: var Table[Digest256, int],
                                visiting: var HashSet[Digest256],
                                okOut: var bool): int =
  if state.mounts.len == 0:
    return 0
  var maxSub = 0
  for _, mVal in state.mounts:
    let cid = mVal.childStepId
    let inStore = cid in store.pinnedMountSnapshots
    let inExtra = (not inStore) and (cid in extraPinned)
    if cid in visiting or ((not inStore) and (not inExtra)):
      okOut = false
      return MaxMountDepth + 1
    var subD: int
    if cid in memo:
      subD = memo[cid]
    else:
      let childSnap = if inStore: store.pinnedMountSnapshots[cid] else: extraPinned[cid]
      visiting.incl(cid)
      subD = computeMountedSubtreeDepth(store, childSnap, extraPinned, memo, visiting, okOut)
      visiting.excl(cid)
      if not okOut:
        return MaxMountDepth + 1
      memo[cid] = subD
    maxSub = max(maxSub, 1 + subD)
  maxSub

func namespaceFits*(snap: LtWorkspaceState, sha1: bool): bool =
  ## Whether a pinned snapshot may be mounted under a parent of this hash namespace. Every entry
  ## binds its namespace into the step id, except that an empty snapshot has none: the SHA-1 and
  ## SHA-256 empty workspaces share one id and one `pinnedMountSnapshots` row.
  snap.sha1Namespace == sha1 or (snap.leaves.len == 0 and snap.mounts.len == 0)

proc checkSnapshotMountClosureAndDepth*(store: RoCaosStore, state: LtWorkspaceState,
                                        outDepth: var int, outErr: var string,
                                        extraPinned: Table[Digest256, LtWorkspaceState] =
                                          initTable[Digest256, LtWorkspaceState]()): bool =
  var memo = initTable[Digest256, int]()
  var visiting = initHashSet[Digest256]()
  var ok = true
  let d = computeMountedSubtreeDepth(store, state, extraPinned, memo, visiting, ok)
  if not ok:
    outErr = "Mounted sub-handle references missing or cyclic pinned snapshot"
    return false
  if d > MaxMountDepth:
    outErr = "Mounted sub-handle depth exceeds MaxMountDepth (" & $MaxMountDepth & ")"
    return false
  outDepth = d
  true

proc reviveMountedSnapshotClosure(store: RoCaosStore, rootSnap: LtWorkspaceState) =
  var visited = initHashSet[Digest256]()
  var stack: seq[LtWorkspaceState] = @[rootSnap]
  while stack.len > 0:
    let st = stack.pop()
    for _, leaf in st.leaves:
      if leaf.oid in store.gitObjects256 and
         store.gitObjects256[leaf.oid].lifecycle != olcReclaimed:
        discard store.reviveGitObjectClosure(leaf.oid)
    for _, mVal in st.mounts:
      if mVal.childStepId notin visited and mVal.childStepId in store.pinnedMountSnapshots:
        visited.incl(mVal.childStepId)
        stack.add(store.pinnedMountSnapshots[mVal.childStepId])

proc validateMountedSnapshotP2Closure*(store: RoCaosStore, rootSnap: LtWorkspaceState,
                                       expectedSha1: bool, outErr: var string): bool =
  var depth = 0
  if not store.checkSnapshotMountClosureAndDepth(rootSnap, depth, outErr):
    return false
  var visited = initHashSet[Digest256]()
  var stack: seq[LtWorkspaceState] = @[rootSnap]
  while stack.len > 0:
    let st = stack.pop()
    if not st.namespaceFits(expectedSha1):
      outErr = "P2 closure violation: mounted snapshot hash namespace mismatch"
      return false
    for path, leaf in st.leaves:
      if isSha1Key(leaf.oid) != expectedSha1:
        outErr = "P2 closure violation: mounted leaf namespace mismatch at '" & path & "'"
        return false
      let ent = GitTreeEntry(mode: leaf.mode, name: "leaf", childOid: leaf.oid)
      if not store.validateParsedGitGraphClosureP2(gokTree, [ent], default(Digest256), @[], outErr):
        return false
    for _, mVal in st.mounts:
      if mVal.childStepId notin store.pinnedMountSnapshots:
        outErr = "P2 closure violation: missing pinned mount snapshot " & digestToHex(mVal.childStepId)
        return false
      if mVal.childStepId notin visited:
        visited.incl(mVal.childStepId)
        stack.add(store.pinnedMountSnapshots[mVal.childStepId])
  true

proc createWorkspace*(store: RoCaosStore, workspaceId: string,
                      sha1: bool = false): tuple[status: WorkspaceOpStatus, createdNew: bool, err: string] =
  if not isValidWorkspaceId(workspaceId):
    return (wosInvalidArg, false, "Invalid workspace_id")
  if workspaceId in store.workspaces:
    if store.workspaces[workspaceId].state.sha1Namespace != sha1:
      return (wosInvalidArg, false, "Workspace '" & workspaceId & "' already exists in a different hash namespace")
    return (wosOk, false, "")
  let ws = LtWorkspace(workspaceId: workspaceId, state: newLtWorkspaceState(sha1))
  store.workspaces[workspaceId] = ws
  (wosOk, true, "")

proc putWorkspaceLeaf*(store: RoCaosStore, workspaceId, path, mode: string,
                       oid: Digest256): tuple[status: WorkspaceOpStatus, err: string] =
  if not isValidWorkspaceId(workspaceId):
    return (wosInvalidArg, "Invalid workspace_id")
  if workspaceId notin store.workspaces:
    return (wosNotFound, "Workspace not found: " & workspaceId)
  var cpath: string
  if not normalizeCanonicalGitPath(path, cpath) or not isValidLeafMode(mode):
    return (wosInvalidArg, "Invalid canonical Git leaf path or mode")
  let ws = store.workspaces[workspaceId]
  let sha1 = ws.state.sha1Namespace
  if isSha1Key(oid) != sha1:
    return (wosInvalidArg, "Leaf OID hash namespace mismatches workspace")
  if not canPlaceLeafAt(ws.state, cpath):
    return (wosInvalidArg, "Prefix shadowing or file/directory conflict at '" & cpath & "'")
  var p2Err: string
  let ent = GitTreeEntry(mode: mode, name: "leaf", childOid: oid)
  if not store.validateParsedGitGraphClosureP2(gokTree, [ent], default(Digest256), @[], p2Err):
    return (wosClosure, p2Err)
  if oid in store.gitObjects256 and store.gitObjects256[oid].lifecycle != olcReclaimed:
    discard store.reviveGitObjectClosure(oid)

  ensureWritable(ws)
  if cpath in ws.state.leaves:
    let old = ws.state.leaves[cpath]
    if old.mode == mode and old.oid == oid:
      return (wosOk, "")
    ltHashSubInPlace(ws.state.ltHash, ltHashForLeaf(sha1, old.mode, cpath, old.oid))
    ws.state.notePrefixEntry(leafSyncEntry(sha1, cpath, old.mode, old.oid), -1)
  else:
    ws.state.addAncestorDirCounts(cpath)
  ws.state.leaves[cpath] = (mode: mode, oid: oid)
  ltHashAddInPlace(ws.state.ltHash, ltHashForLeaf(sha1, mode, cpath, oid))
  ws.state.notePrefixEntry(leafSyncEntry(sha1, cpath, mode, oid), 1)
  ws.state.stepIdValid = false
  (wosOk, "")

proc deleteWorkspaceLeaf*(store: RoCaosStore, workspaceId, path: string): tuple[status: WorkspaceOpStatus, err: string] =
  if not isValidWorkspaceId(workspaceId):
    return (wosInvalidArg, "Invalid workspace_id")
  if workspaceId notin store.workspaces:
    return (wosNotFound, "Workspace not found: " & workspaceId)
  var cpath: string
  if not normalizeCanonicalGitPath(path, cpath):
    return (wosInvalidArg, "Invalid canonical Git leaf path")
  let ws = store.workspaces[workspaceId]
  if cpath notin ws.state.leaves:
    return (wosNotFound, "Leaf not found in workspace: " & cpath)
  ensureWritable(ws)
  let old = ws.state.leaves[cpath]
  ltHashSubInPlace(ws.state.ltHash, ltHashForLeaf(ws.state.sha1Namespace, old.mode, cpath, old.oid))
  ws.state.leaves.del(cpath)
  ws.state.removeAncestorDirCounts(cpath)
  ws.state.notePrefixEntry(leafSyncEntry(ws.state.sha1Namespace, cpath, old.mode, old.oid), -1)
  ws.state.stepIdValid = false
  (wosOk, "")

proc mountWorkspaceSubhandle*(store: RoCaosStore, parentId, prefix, childId: string): tuple[
    status: WorkspaceOpStatus, childStepId: Digest256, err: string] =
  if not isValidWorkspaceId(parentId) or not isValidWorkspaceId(childId):
    return (wosInvalidArg, default(Digest256), "Invalid workspace_id")
  if parentId == childId:
    return (wosInvalidArg, default(Digest256), "Cannot self-mount workspace '" & parentId & "'")
  var cprefix: string
  if not normalizeCanonicalGitPath(prefix, cprefix):
    return (wosInvalidArg, default(Digest256), "Invalid canonical mount prefix")
  if parentId notin store.workspaces or childId notin store.workspaces:
    return (wosNotFound, default(Digest256), "Parent or child workspace not found")
  let parent = store.workspaces[parentId]
  let child = store.workspaces[childId]
  let sha1 = parent.state.sha1Namespace
  if sha1 != child.state.sha1Namespace:
    return (wosInvalidArg, default(Digest256), "Parent and child workspaces have different hash namespaces")
  if not canPlaceMountAt(parent.state, cprefix, allowReplaceSameMount = true):
    return (wosInvalidArg, default(Digest256), "Mount prefix '" & cprefix & "' shadows or is shadowed by existing entry")

  var childDepth = 0
  var dErr: string
  if not store.checkSnapshotMountClosureAndDepth(child.state, childDepth, dErr):
    return (wosInvalidArg, default(Digest256), dErr)
  if childDepth + 1 > MaxMountDepth:
    return (wosInvalidArg, default(Digest256), "Mount exceeds MaxMountDepth (" & $MaxMountDepth & ")")

  let cStep = child.state.stepId()
  child.state.frozen = true
  store.pinnedMountSnapshots[cStep] = child.state

  ensureWritable(parent)
  if cprefix in parent.state.mounts:
    let oldM = parent.state.mounts[cprefix]
    if oldM.childStepId == cStep:
      parent.state.mounts[cprefix] = (childStepId: cStep, childHintId: childId)
      return (wosOk, cStep, "")
    ltHashSubInPlace(parent.state.ltHash, ltHashForMount(sha1, cprefix, oldM.childStepId))
    parent.state.notePrefixEntry(mountSyncEntry(sha1, cprefix, oldM.childStepId), -1)
  else:
    parent.state.addAncestorDirCounts(cprefix)
  parent.state.mounts[cprefix] = (childStepId: cStep, childHintId: childId)
  ltHashAddInPlace(parent.state.ltHash, ltHashForMount(sha1, cprefix, cStep))
  parent.state.notePrefixEntry(mountSyncEntry(sha1, cprefix, cStep), 1)
  parent.state.stepIdValid = false
  (wosOk, cStep, "")

proc unmountWorkspaceSubhandle*(store: RoCaosStore, parentId, prefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  if not isValidWorkspaceId(parentId):
    return (wosInvalidArg, "Invalid workspace_id")
  if parentId notin store.workspaces:
    return (wosNotFound, "Workspace not found: " & parentId)
  var cprefix: string
  if not normalizeCanonicalGitPath(prefix, cprefix):
    return (wosInvalidArg, "Invalid canonical mount prefix")
  let parent = store.workspaces[parentId]
  if cprefix notin parent.state.mounts:
    return (wosNotFound, "Mount prefix not found: " & cprefix)
  ensureWritable(parent)
  let oldM = parent.state.mounts[cprefix]
  ltHashSubInPlace(parent.state.ltHash, ltHashForMount(parent.state.sha1Namespace, cprefix, oldM.childStepId))
  parent.state.mounts.del(cprefix)
  parent.state.removeAncestorDirCounts(cprefix)
  parent.state.notePrefixEntry(mountSyncEntry(parent.state.sha1Namespace, cprefix, oldM.childStepId), -1)
  parent.state.stepIdValid = false
  (wosOk, "")

proc moveWorkspaceMount*(store: RoCaosStore, parentId, oldPrefix, newPrefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  ## Atomically re-prefixes an active sub-handle mount in `O(1)` (`1` subtract + `1` add on `LtHash1024`),
  ## supporting sibling/cross-tree moves, hoists (`"foo/sub" -> "foo"`), and wraps (`"foo" -> "foo/sub"`).
  if not isValidWorkspaceId(parentId):
    return (wosInvalidArg, "Invalid workspace_id")
  if parentId notin store.workspaces:
    return (wosNotFound, "Workspace not found: " & parentId)
  var cOld, cNew: string
  if not normalizeCanonicalGitPath(oldPrefix, cOld) or not normalizeCanonicalGitPath(newPrefix, cNew):
    return (wosInvalidArg, "Invalid canonical mount prefix")
  let parent = store.workspaces[parentId]
  if cOld notin parent.state.mounts:
    return (wosNotFound, "Mount prefix not found: " & cOld)
  if cOld == cNew:
    return (wosOk, "")

  # O(depth) non-shadowing preflight as if `cOld` were removed, before mutating/cloning!
  let st = parent.state
  if cNew in st.leaves or cNew in st.mounts:
    return (wosInvalidArg, "Target mount prefix '" & cNew & "' collides with existing entry")
  let effChildCnt = st.dirChildCounts.getOrDefault(cNew, 0) - (if isStrictAncestorPrefix(cNew, cOld): 1 else: 0)
  if effChildCnt > 0:
    return (wosInvalidArg, "Target mount prefix '" & cNew & "' shadows existing descendant entries")
  for i in 0 ..< cNew.len:
    if cNew[i] == '/':
      let anc = cNew[0 ..< i]
      if anc in st.leaves or (anc in st.mounts and anc != cOld):
        return (wosInvalidArg, "Target mount prefix '" & cNew & "' is shadowed by ancestor '" & anc & "'")

  ensureWritable(parent)
  let sha1 = parent.state.sha1Namespace
  let mVal = parent.state.mounts[cOld]
  ltHashSubInPlace(parent.state.ltHash, ltHashForMount(sha1, cOld, mVal.childStepId))
  parent.state.mounts.del(cOld)
  parent.state.removeAncestorDirCounts(cOld)

  parent.state.mounts[cNew] = mVal
  parent.state.addAncestorDirCounts(cNew)
  ltHashAddInPlace(parent.state.ltHash, ltHashForMount(sha1, cNew, mVal.childStepId))
  parent.state.notePrefixEntry(mountSyncEntry(sha1, cOld, mVal.childStepId), -1)
  parent.state.notePrefixEntry(mountSyncEntry(sha1, cNew, mVal.childStepId), 1)
  parent.state.stepIdValid = false
  (wosOk, "")

proc tryGetWorkspaceStepId*(store: RoCaosStore, workspaceId: string,
                            outStepId: var Digest256): WorkspaceOpStatus =
  if not isValidWorkspaceId(workspaceId):
    return wosInvalidArg
  if workspaceId notin store.workspaces:
    return wosNotFound
  outStepId = store.workspaces[workspaceId].state.stepId()
  wosOk

proc getWorkspaceStepId*(store: RoCaosStore, workspaceId: string): Digest256 =
  doAssert workspaceId in store.workspaces, "Workspace not found: " & workspaceId
  store.workspaces[workspaceId].state.stepId()

proc tryGetWorkspaceLtHash*(store: RoCaosStore, workspaceId: string,
                            outLtHash: var LtHash1024): WorkspaceOpStatus =
  if not isValidWorkspaceId(workspaceId):
    return wosInvalidArg
  if workspaceId notin store.workspaces:
    return wosNotFound
  outLtHash = store.workspaces[workspaceId].state.ltHash
  wosOk

proc getWorkspaceLtHash*(store: RoCaosStore, workspaceId: string): LtHash1024 =
  doAssert workspaceId in store.workspaces, "Workspace not found: " & workspaceId
  store.workspaces[workspaceId].state.ltHash

proc workspaceSyncEntries*(state: LtWorkspaceState): seq[WorkspaceSyncEntry] =
  result = newSeqOfCap[WorkspaceSyncEntry](state.leaves.len + state.mounts.len)
  for path, leaf in state.leaves:
    result.add(WorkspaceSyncEntry(
      kind: wsekLeaf,
      sha1Namespace: state.sha1Namespace,
      mode: leaf.mode,
      path: path,
      targetId: leaf.oid
    ))
  for prefix, mVal in state.mounts:
    result.add(WorkspaceSyncEntry(
      kind: wsekMount,
      sha1Namespace: state.sha1Namespace,
      mode: "",
      path: prefix,
      targetId: mVal.childStepId
    ))

func verifyMountedSubhandleEntries*(expectedChildStepId: Digest256,
                                    sha1Namespace: bool,
                                    entries: openArray[WorkspaceSyncEntry]): bool =
  ## Mount-boundary partial verification: checks canonical paths + prefix non-shadowing +
  ## absence of duplicates across `entries`, sums their `LtHash1024` vectors, and verifies
  ## `ltHashStepId(sum) == expectedChildStepId` without needing the parent's other directories.
  var tmp = newLtWorkspaceState(sha1Namespace)
  for e in entries:
    if e.sha1Namespace != sha1Namespace or not validateSyncEntry(e):
      return false
    case e.kind
    of wsekLeaf:
      if e.path in tmp.leaves or not canPlaceLeafAt(tmp, e.path):
        return false
      tmp.leaves[e.path] = (mode: e.mode, oid: e.targetId)
      tmp.addAncestorDirCounts(e.path)
    of wsekMount:
      if not canPlaceMountAt(tmp, e.path, allowReplaceSameMount = false):
        return false
      tmp.mounts[e.path] = (childStepId: e.targetId, childHintId: "")
      tmp.addAncestorDirCounts(e.path)
  ltHashAccumulateSyncEntries(tmp.ltHash, entries)
  ltHashStepId(tmp.ltHash) == expectedChildStepId

proc applyWorkspaceBatchDelta*(store: RoCaosStore, dstId: string, sha1: bool,
                               delta: WorkspaceBatchDelta,
                               outErr: var string,
                               mergedPrefix: ref RatelessPrefix128 = nil): WorkspaceOpStatus =
  ## Atomically validates and applies a `WorkspaceBatchDelta` (from 3-way merge or IBLT apply),
  ## verifying `P2` closure, prefix non-shadowing, and `stepId == delta.expectedFinalStepId`
  ## BEFORE mutating `store.workspaces`.
  ## `mergedPrefix`, if given, is the already known sketch prefix of the resulting entry set and
  ## replaces the per-entry cache updates.
  if not isValidWorkspaceId(dstId):
    outErr = "Invalid destination workspace_id"
    return wosInvalidArg

  var trial: LtWorkspaceState
  if delta.cloneFromWorkspaceId.len > 0:
    if delta.cloneFromWorkspaceId notin store.workspaces:
      outErr = "Merge clone source workspace not found: " & delta.cloneFromWorkspaceId
      return wosNotFound
    let srcWs = store.workspaces[delta.cloneFromWorkspaceId]
    if srcWs.state.sha1Namespace != sha1:
      outErr = "Source workspace hash namespace mismatch"
      return wosInvalidArg
    if dstId in store.workspaces and store.workspaces[dstId].state.sha1Namespace != sha1:
      outErr = "Destination workspace already exists in a different hash namespace"
      return wosInvalidArg
    trial = cloneWorkspaceState(srcWs.state)
  else:
    if dstId notin store.workspaces:
      outErr = "Workspace not found: " & dstId
      return wosNotFound
    if store.workspaces[dstId].state.sha1Namespace != sha1:
      outErr = "Workspace hash namespace mismatch"
      return wosInvalidArg
    trial = cloneWorkspaceState(store.workspaces[dstId].state)

  if mergedPrefix != nil:
    trial.prefixCacheValid = false ## Assigned as a whole below
  # Removed and added entries; hashed together once every path has been checked.
  var subs, adds: seq[WorkspaceSyncEntry]

  # 1. Process mount deletions & leaf deletions first so freed prefixes don't falsely shadow additions
  for mPrefix in delta.delMounts:
    var cp: string
    if not normalizeCanonicalGitPath(mPrefix, cp) or cp notin trial.mounts:
      outErr = "Batch delete references absent or invalid mount prefix '" & mPrefix & "'"
      return wosCorruption
    let oldM = trial.mounts[cp]
    subs.add(mountSyncEntry(sha1, cp, oldM.childStepId))
    trial.mounts.del(cp)
    trial.removeAncestorDirCounts(cp)

  for lPath in delta.delLeaves:
    var cp: string
    if not normalizeCanonicalGitPath(lPath, cp) or cp notin trial.leaves:
      outErr = "Batch delete references absent or invalid leaf path '" & lPath & "'"
      return wosCorruption
    let oldL = trial.leaves[cp]
    subs.add(leafSyncEntry(sha1, cp, oldL.mode, oldL.oid))
    trial.leaves.del(cp)
    trial.removeAncestorDirCounts(cp)

  # 2. Validate P2 closure and apply leaf puts
  for item in delta.putLeaves:
    var cp: string
    if not normalizeCanonicalGitPath(item.path, cp) or not isValidLeafMode(item.mode) or
       isSha1Key(item.oid) != sha1:
      outErr = "Invalid leaf in batch apply: '" & item.path & "'"
      return wosInvalidArg
    if not canPlaceLeafAt(trial, cp):
      outErr = "Prefix shadowing conflict at '" & cp & "'"
      return wosConflict
    let ent = GitTreeEntry(mode: item.mode, name: "leaf", childOid: item.oid)
    if not store.validateParsedGitGraphClosureP2(gokTree, [ent], default(Digest256), @[], outErr):
      return wosClosure
    if cp in trial.leaves:
      let oldL = trial.leaves[cp]
      subs.add(leafSyncEntry(sha1, cp, oldL.mode, oldL.oid))
    else:
      trial.addAncestorDirCounts(cp)
    trial.leaves[cp] = (mode: item.mode, oid: item.oid)
    adds.add(leafSyncEntry(sha1, cp, item.mode, item.oid))

  # 3. Validate P2 closure / depth and apply mount puts (supporting bottom-up synced live workspaces!)
  var pendingPins: seq[tuple[stepId: Digest256, state: LtWorkspaceState]]
  var pendingPinMap = initTable[Digest256, LtWorkspaceState]()
  for item in delta.putMounts:
    var cp: string
    if not normalizeCanonicalGitPath(item.prefix, cp):
      outErr = "Invalid mount prefix in batch apply: '" & item.prefix & "'"
      return wosInvalidArg
    if item.childHintId.len > 0 and not isValidWorkspaceId(item.childHintId):
      outErr = "Invalid mount childHintId in batch apply"
      return wosInvalidArg
    if not canPlaceMountAt(trial, cp, allowReplaceSameMount = true):
      outErr = "Mount prefix shadowing conflict at '" & cp & "'"
      return wosConflict
    var snap: LtWorkspaceState = nil
    if item.childStepId in store.pinnedMountSnapshots:
      snap = store.pinnedMountSnapshots[item.childStepId]
    elif item.childStepId in pendingPinMap:
      snap = pendingPinMap[item.childStepId]
    else:
      for _, candWs in store.workspaces:
        if candWs != nil and candWs.state != nil and
           candWs.state.sha1Namespace == sha1 and
           candWs.state.stepId() == item.childStepId:
          snap = candWs.state
          break
      if snap == nil:
        outErr = "P2 closure violation: missing pinned mount snapshot " & digestToHex(item.childStepId)
        return wosClosure
      pendingPinMap[item.childStepId] = snap
      pendingPins.add((stepId: item.childStepId, state: snap))
    if not store.validateMountedSnapshotP2Closure(snap, sha1, outErr):
      return wosClosure
    if cp in trial.mounts:
      let oldM = trial.mounts[cp]
      subs.add(mountSyncEntry(sha1, cp, oldM.childStepId))
    else:
      trial.addAncestorDirCounts(cp)
    trial.mounts[cp] = (childStepId: item.childStepId, childHintId: item.childHintId)
    adds.add(mountSyncEntry(sha1, cp, item.childStepId))

  var totalDepth = 0
  if not store.checkSnapshotMountClosureAndDepth(trial, totalDepth, outErr, pendingPinMap):
    return wosInvalidArg

  ltHashAccumulateSyncEntries(trial.ltHash, subs, subtract = true)
  ltHashAccumulateSyncEntries(trial.ltHash, adds)
  trial.stepIdValid = false
  let finalStep = trial.stepId()
  if finalStep != delta.expectedFinalStepId:
    outErr = "Batch apply LtHash1024 step commitment mismatch"
    return wosCorruption

  # Pin any newly promoted live sub-handle workspace snapshots, revive tombstones (`P5`), and commit
  for pin in pendingPins:
    pin.state.frozen = true
    store.pinnedMountSnapshots[pin.stepId] = pin.state
  for item in delta.putLeaves:
    if item.oid in store.gitObjects256 and store.gitObjects256[item.oid].lifecycle != olcReclaimed:
      discard store.reviveGitObjectClosure(item.oid)
  for item in delta.putMounts:
    store.reviveMountedSnapshotClosure(store.pinnedMountSnapshots[item.childStepId])
  if delta.cloneFromWorkspaceId.len > 0:
    for _, leaf in trial.leaves:
      if leaf.oid in store.gitObjects256 and store.gitObjects256[leaf.oid].lifecycle != olcReclaimed:
        discard store.reviveGitObjectClosure(leaf.oid)
    for _, mVal in trial.mounts:
      if mVal.childStepId in store.pinnedMountSnapshots:
        store.reviveMountedSnapshotClosure(store.pinnedMountSnapshots[mVal.childStepId])

  if mergedPrefix != nil:
    trial.cachedPrefix128 = mergedPrefix[]
    trial.prefixCacheValid = true
  else:
    # Only after the commitment check: a refused delta costs no sketch hashing.
    for e in subs: trial.notePrefixEntry(e, -1)
    for e in adds: trial.notePrefixEntry(e, 1)

  if dstId in store.workspaces:
    store.workspaces[dstId].state = trial
  else:
    store.workspaces[dstId] = LtWorkspace(workspaceId: dstId, state: trial)
  outErr = ""
  wosOk

type
  UniformWsEntry = object
    present: bool
    isMount: bool
    mode: string
    targetId: Digest256
    hintId: string

func lookupUniformEntry(st: LtWorkspaceState, key: string): UniformWsEntry {.inline.} =
  if key in st.leaves:
    let l = st.leaves[key]
    return UniformWsEntry(present: true, isMount: false, mode: l.mode, targetId: l.oid)
  if key in st.mounts:
    let m = st.mounts[key]
    return UniformWsEntry(present: true, isMount: true, mode: "", targetId: m.childStepId, hintId: m.childHintId)
  UniformWsEntry(present: false)

func sameUniformTarget(a, b: UniformWsEntry): bool {.inline.} =
  if a.present != b.present: return false
  if not a.present: return true
  a.isMount == b.isMount and a.mode == b.mode and a.targetId == b.targetId

func ltHashForUniformEntry(sha1: bool, key: string, u: UniformWsEntry): LtHash1024 =
  if not u.present:
    return ltHashZero()
  if u.isMount:
    ltHashForMount(sha1, key, u.targetId)
  else:
    ltHashForLeaf(sha1, u.mode, key, u.targetId)

proc planMergeWorkspaces3Way*(store: RoCaosStore, baseId, branchAId, branchBId, dstId: string,
                              outSha1: var bool,
                              outDelta: var WorkspaceBatchDelta,
                              outDisjoint: var bool,
                              outErr: var string): WorkspaceOpStatus =
  if not isValidWorkspaceId(baseId) or not isValidWorkspaceId(branchAId) or
     not isValidWorkspaceId(branchBId) or not isValidWorkspaceId(dstId):
    outErr = "Invalid workspace_id in 3-way merge"
    return wosInvalidArg
  if baseId notin store.workspaces or branchAId notin store.workspaces or branchBId notin store.workspaces:
    outErr = "Base or branch workspace not found in 3-way merge"
    return wosNotFound
  let baseSt = store.workspaces[baseId].state
  let aSt = store.workspaces[branchAId].state
  let bSt = store.workspaces[branchBId].state
  let sha1 = baseSt.sha1Namespace
  if aSt.sha1Namespace != sha1 or bSt.sha1Namespace != sha1:
    outErr = "Cannot 3-way merge workspaces across SHA-1 and SHA-256 namespaces"
    return wosInvalidArg
  if dstId in store.workspaces and store.workspaces[dstId].state.sha1Namespace != sha1:
    outErr = "Destination workspace exists in a different hash namespace"
    return wosInvalidArg

  outSha1 = sha1
  # Collect keys differing between base and B (plus keys differing between base and A for conflict check)
  var changedB: seq[string]
  var seenB = initHashSet[string]()
  for k in bSt.leaves.keys:
    if not sameUniformTarget(lookupUniformEntry(baseSt, k), lookupUniformEntry(bSt, k)):
      changedB.add(k); seenB.incl(k)
  for k in bSt.mounts.keys:
    if k notin seenB and not sameUniformTarget(lookupUniformEntry(baseSt, k), lookupUniformEntry(bSt, k)):
      changedB.add(k); seenB.incl(k)
  for k in baseSt.leaves.keys:
    if k notin seenB and not sameUniformTarget(lookupUniformEntry(baseSt, k), lookupUniformEntry(bSt, k)):
      changedB.add(k); seenB.incl(k)
  for k in baseSt.mounts.keys:
    if k notin seenB and not sameUniformTarget(lookupUniformEntry(baseSt, k), lookupUniformEntry(bSt, k)):
      changedB.add(k); seenB.incl(k)
  changedB.sort()

  var overlapDuplicateDelta = ltHashZero()
  outDisjoint = true
  outDelta = WorkspaceBatchDelta(cloneFromWorkspaceId: branchAId)

  for k in changedB:
    let uBase = lookupUniformEntry(baseSt, k)
    let uA = lookupUniformEntry(aSt, k)
    let uB = lookupUniformEntry(bSt, k)
    let aChanged = not sameUniformTarget(uBase, uA)
    if aChanged:
      if not sameUniformTarget(uA, uB):
        outErr = "3-way merge conflict on '" & k & "'"
        return wosConflict
      # Both A and B performed the exact same idempotent edit on `k`:
      # `branchA` already carries `uA`, and `(L_A + L_B - L_base)` double-counted `(H(uA) - H(uBase))`.
      outDisjoint = false
      let dupStep = ltHashSub(ltHashForUniformEntry(sha1, k, uA), ltHashForUniformEntry(sha1, k, uBase))
      ltHashAddInPlace(overlapDuplicateDelta, dupStep)
      continue

    # `A` left `k` untouched (`uA == uBase`); apply `B`'s change onto clone(A)!
    if uA.present:
      if uA.isMount:
        if (not uB.present) or (not uB.isMount):
          outDelta.delMounts.add(k)
      else:
        if (not uB.present) or uB.isMount:
          outDelta.delLeaves.add(k)
    if uB.present:
      if uB.isMount:
        outDelta.putMounts.add((prefix: k, childStepId: uB.targetId, childHintId: uB.hintId))
      else:
        outDelta.putLeaves.add((path: k, mode: uB.mode, oid: uB.targetId))

  let algebraicMergedLt =
    if outDisjoint:
      ltHashMerge3Way(baseSt.ltHash, aSt.ltHash, bSt.ltHash)
    else:
      ltHashSub(ltHashMerge3Way(baseSt.ltHash, aSt.ltHash, bSt.ltHash), overlapDuplicateDelta)
  outDelta.expectedFinalStepId = ltHashStepId(algebraicMergedLt)
  outErr = ""
  wosOk

proc mergeWorkspaces3Way*(store: RoCaosStore, baseId, branchAId, branchBId, dstId: string): tuple[
    status: WorkspaceOpStatus, stepId: Digest256, err: string] =
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var disjoint: bool
  var err: string
  let planSt = store.planMergeWorkspaces3Way(baseId, branchAId, branchBId, dstId, sha1, delta, disjoint, err)
  if planSt != wosOk:
    return (planSt, default(Digest256), err)
  let expectedRing =
    if disjoint:
      ltHashMerge3Way(
        store.workspaces[baseId].state.ltHash,
        store.workspaces[branchAId].state.ltHash,
        store.workspaces[branchBId].state.ltHash
      )
    else:
      ltHashZero()
  # Combine before applying: `dstId` may be one of the operands.
  var mergedPrefix: ref RatelessPrefix128 = nil
  if disjoint:
    let baseSt = store.workspaces[baseId].state
    let aSt = store.workspaces[branchAId].state
    let bSt = store.workspaces[branchBId].state
    if baseSt.prefixCacheValid and aSt.prefixCacheValid and bSt.prefixCacheValid:
      new(mergedPrefix)
      combineRatelessPrefix3Way(mergedPrefix[], baseSt.cachedPrefix128,
                                aSt.cachedPrefix128, bSt.cachedPrefix128)
  let appSt = store.applyWorkspaceBatchDelta(dstId, sha1, delta, err, mergedPrefix)
  if appSt != wosOk:
    return (appSt, default(Digest256), err)
  if disjoint:
    doAssert store.workspaces[dstId].state.ltHash == expectedRing
  (wosOk, store.workspaces[dstId].state.stepId(), "")

proc walkSplicedWorkspaceState(store: RoCaosStore, st: LtWorkspaceState,
                               expectedSha1: bool, curPrefix: string, depth: int,
                               accLeaves: var seq[GitTreeLeaf],
                               outErr: var string): WorkspaceOpStatus =
  if depth > MaxMountDepth:
    outErr = "Mounted sub-handle depth exceeds MaxMountDepth (" & $MaxMountDepth & ")"
    return wosInvalidArg
  if not st.namespaceFits(expectedSha1):
    outErr = "Mounted snapshot hash namespace mismatch"
    return wosCorruption
  for path, leaf in st.leaves:
    let fullPath = if curPrefix.len == 0: path else: curPrefix & "/" & path
    accLeaves.add(GitTreeLeaf(path: fullPath, mode: leaf.mode, oid: leaf.oid))
  for mPrefix, mVal in st.mounts:
    if mVal.childStepId notin store.pinnedMountSnapshots:
      outErr = "Missing pinned mount snapshot " & digestToHex(mVal.childStepId)
      return wosCorruption
    let subPrefix = if curPrefix.len == 0: mPrefix else: curPrefix & "/" & mPrefix
    let subSt = store.walkSplicedWorkspaceState(
      store.pinnedMountSnapshots[mVal.childStepId], expectedSha1, subPrefix, depth + 1, accLeaves, outErr
    )
    if subSt != wosOk:
      return subSt
  wosOk

proc collectSplicedWorkspaceLeaves*(store: RoCaosStore, workspaceId: string,
                                    outLeaves: var seq[GitTreeLeaf],
                                    outSha1: var bool,
                                    outErr: var string): WorkspaceOpStatus =
  if not isValidWorkspaceId(workspaceId):
    outErr = "Invalid workspace_id"
    return wosInvalidArg
  if workspaceId notin store.workspaces:
    outErr = "Workspace not found: " & workspaceId
    return wosNotFound
  let ws = store.workspaces[workspaceId]
  outSha1 = ws.state.sha1Namespace
  outLeaves = @[]
  let st = store.walkSplicedWorkspaceState(ws.state, outSha1, "", 0, outLeaves, outErr)
  if st != wosOk:
    outLeaves = @[]
    return st
  outLeaves.sort(proc(a, b: GitTreeLeaf): int = cmp(a.path, b.path))
  outErr = ""
  wosOk

proc encodeWorkspaceRatelessIblt*(store: RoCaosStore, workspaceId: string,
                                  bucketCount: int,
                                  outWire: var seq[byte],
                                  outErr: var string): WorkspaceOpStatus =
  if not isValidWorkspaceId(workspaceId) or bucketCount < 1 or bucketCount > MaxRatelessBuckets:
    outErr = "Invalid workspace_id or bucket_count"
    return wosInvalidArg
  if workspaceId notin store.workspaces:
    outErr = "Workspace not found: " & workspaceId
    return wosNotFound
  let st = store.workspaces[workspaceId].state
  if bucketCount <= RatelessPrefixBuckets:
    if not st.prefixCacheValid:
      # First call since creation or load: one `O(n)` pass, then kept up to date by mutations.
      # Writing into a frozen (shared) state is fine: the cache is a function of its entries.
      let full = encodeRatelessSketch(workspaceSyncEntries(st), RatelessPrefixBuckets)
      for i in 0 ..< RatelessPrefixBuckets:
        st.cachedPrefix128[i] = full[i]
      st.prefixCacheValid = true
    outWire = serializeRatelessSketch(st.cachedPrefix128.toOpenArray(0, bucketCount - 1), st.stepId())
  else:
    let buckets = encodeRatelessSketch(workspaceSyncEntries(st), bucketCount)
    outWire = serializeRatelessSketch(buckets, st.stepId())
  outErr = ""
  wosOk

proc planWorkspaceRatelessIbltReconcile*(store: RoCaosStore, localId: string,
                                         remoteWireBytes: openArray[byte],
                                         outSha1: var bool,
                                         outDelta: var WorkspaceBatchDelta,
                                         outAdded, outRemoved: var int,
                                         outErr: var string): WorkspaceOpStatus =
  if not isValidWorkspaceId(localId):
    outErr = "Invalid local workspace_id"
    return wosInvalidArg
  if localId notin store.workspaces:
    outErr = "Workspace not found: " & localId
    return wosNotFound
  let ws = store.workspaces[localId]
  outSha1 = ws.state.sha1Namespace
  let localEntries = workspaceSyncEntries(ws.state)
  let rec = reconcileRatelessWireSketch(localEntries, ws.state.ltHash, outSha1, remoteWireBytes)
  case rec.status
  of rsNeedMoreBuckets:
    outErr = rec.err
    return wosConflict
  of rsCorruptSketch, rsLtHashMismatch:
    outErr = rec.err
    return wosCorruption
  of rsOk:
    discard

  # Verify resulting tree structure is prefix non-shadowing even when `applyToLocal == false`
  var delta = WorkspaceBatchDelta(
    cloneFromWorkspaceId: "",
    expectedFinalStepId: rec.verifiedRemoteStepId
  )
  for e in rec.localOnly:
    case e.kind
    of wsekMount:
      if e.path notin ws.state.mounts:
        outErr = "Peeled localOnly mount does not match local state"
        return wosCorruption
      delta.delMounts.add(e.path)
    of wsekLeaf:
      if e.path notin ws.state.leaves:
        outErr = "Peeled localOnly leaf does not match local state"
        return wosCorruption
      delta.delLeaves.add(e.path)

  for e in rec.remoteOnly:
    case e.kind
    of wsekLeaf:
      delta.putLeaves.add((path: e.path, mode: e.mode, oid: e.targetId))
    of wsekMount:
      delta.putMounts.add((prefix: e.path, childStepId: e.targetId, childHintId: ""))

  # Structural non-shadowing check on a trial clone (independent of P2 blob presence)
  var structural = cloneWorkspaceState(ws.state)
  structural.prefixCacheValid = false ## Discarded after the shadowing checks
  for mp in delta.delMounts:
    structural.mounts.del(mp)
    structural.removeAncestorDirCounts(mp)
  for lp in delta.delLeaves:
    structural.leaves.del(lp)
    structural.removeAncestorDirCounts(lp)
  for item in delta.putLeaves:
    if item.path in structural.leaves:
      # Overwriting existing leaf means old leaf should have been in localOnly!
      outErr = "Byzantine remoteOnly entry overwrites un-removed local leaf '" & item.path & "'"
      return wosCorruption
    if not canPlaceLeafAt(structural, item.path):
      outErr = "Byzantine remote sketch creates illegal shadowing leaf '" & item.path & "'"
      return wosCorruption
    structural.leaves[item.path] = (mode: item.mode, oid: item.oid)
    structural.addAncestorDirCounts(item.path)
  for item in delta.putMounts:
    if not canPlaceMountAt(structural, item.prefix, allowReplaceSameMount = false):
      outErr = "Byzantine remote sketch creates illegal shadowing mount '" & item.prefix & "'"
      return wosCorruption
    structural.mounts[item.prefix] = (childStepId: item.childStepId, childHintId: item.childHintId)
    structural.addAncestorDirCounts(item.prefix)

  outDelta = delta
  outAdded = rec.remoteOnly.len
  outRemoved = rec.localOnly.len
  outErr = ""
  wosOk

proc reconcileWorkspaceRatelessIblt*(store: RoCaosStore, localId: string,
                                     remoteWireBytes: openArray[byte],
                                     applyToLocal: bool): tuple[
                                       status: WorkspaceOpStatus,
                                       addedCount, removedCount: int,
                                       err: string] =
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var added, removed: int
  var err: string
  let st = store.planWorkspaceRatelessIbltReconcile(localId, remoteWireBytes, sha1, delta, added, removed, err)
  if st != wosOk:
    return (st, 0, 0, err)
  if applyToLocal:
    let appSt = store.applyWorkspaceBatchDelta(localId, sha1, delta, err)
    if appSt != wosOk:
      return (appSt, 0, 0, err)
  (wosOk, added, removed, "")

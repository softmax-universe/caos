## Pure-Nim 1-RTT `O(Delta)` Rateless IBLT Set Reconciler + `LtHash1024` Byzantine Verifier.
##
## Implements Yang et al. (SIGCOMM 2024) Rateless Invertible Bloom Lookup Tables with:
##   - Pure-integer `SHAKE128` index stream (`isqrt64`, zero floating-point instructions),
##   - Self-identifying `214`-byte fixed chunks (`192`-byte payload slice) supporting arbitrary
##     canonical Git paths `1 .. 65,535` bytes (`<= 155`-byte paths fit in a single symbol),
##   - `128`-bit (`16`-byte) `SHAKE128` bucket checksums (`2^-128` false-singleton rate),
##   - Compact `"RIB1"` wire format (`236` bytes/bucket + `senderStepId` + 16-byte SHA-256 tag),
##   - Post-peel `LtHash1024` algebraic state commitment verification (`rsLtHashMismatch` on
##     poisoned or Byzantine sketches).

import std/[algorithm, heapqueue, sets, strutils, tables]
import ./rocaos_crypto

const
  MaxWorkspacePathDepth* = 256
  MaxWorkspacePathBytes* = 65535
  RibltChunkPayloadBytes* = 192
  RibltSymbolBytes* = 214
  RibltBucketWireBytes* = 236
  MaxRatelessBuckets* = 4_194_304
  RatelessPrefixBuckets* = 128
  RibltWireMagic = "RIB1"
  RibltWireHeaderBytes = 4 + 4 + 32 ## "RIB1" + numBuckets:u32BE + senderStepId:32B
  RibltWireTagBytes = 16            ## Trailing 16-byte SHA-256 integrity tag

  RibltSha1KeyMarker: array[12, byte] = [
    0'u8, byte('R'), byte('o'), byte('C'), byte('A'), byte('O'), byte('S'),
    byte('-'), byte('S'), byte('H'), byte('A'), byte('1')
  ]

type
  WorkspaceSyncEntryKind* = enum
    wsekLeaf  = 0'u8
    wsekMount = 1'u8

  WorkspaceSyncEntry* = object
    kind*: WorkspaceSyncEntryKind
    sha1Namespace*: bool
    mode*: string       ## "100644", "100755", "120000", "160000" for wsekLeaf; "" for wsekMount
    path*: string       ## Canonical relative Git path or mount prefix (1 .. 65535 bytes)
    targetId*: Digest256 ## Widened SHA-1 or SHA-256 blob/gitlink OID for wsekLeaf; childStepId for wsekMount

  RibltSymbol214* = array[RibltSymbolBytes, byte]

  RatelessIbltBucket* = object
    count*: int32
    checksum128*: array[16, byte]
    symbolXor*: RibltSymbol214

  RatelessPrefix128* = array[RatelessPrefixBuckets, RatelessIbltBucket]
    ## Buckets `0 ..< 128` of a set's sketch. Bucket `i` does not depend on how many buckets are
    ## produced, and a bucket is a signed count plus XORs, so entries can be added and removed.

  ReconcileStatus* = enum
    rsOk
    rsNeedMoreBuckets
    rsCorruptSketch
    rsLtHashMismatch

  ReconcileResult* = object
    status*: ReconcileStatus
    remoteOnly*: seq[WorkspaceSyncEntry]
    localOnly*: seq[WorkspaceSyncEntry]
    verifiedRemoteLtHash*: LtHash1024
    verifiedRemoteStepId*: Digest256
    bucketsUsed*: int
    err*: string

  SymbolBucketStream* = object
    xof: ShakeXofState
    started: bool
    curIdx: int

  EncoderHeapItem = object
    bucketIdx: int
    symIdx: int

  RatelessEncoder* = object
    symbols: seq[RibltSymbol214]
    checksums: seq[array[16, byte]]
    streams: seq[SymbolBucketStream]
    heap: HeapQueue[EncoderHeapItem]
    nextEmitIdx: int

  PeeledSymbolRecord = object
    sym: RibltSymbol214
    chk: array[16, byte]
    sign: int32 ## +1 remoteOnly, -1 localOnly
    stream: SymbolBucketStream

  RatelessDecoder* = object
    localEnc: RatelessEncoder
    localEntryKeys: HashSet[string]
    localLtHash: LtHash1024
    sha1Namespace: bool
    hasExpectedRemoteStepId: bool
    expectedRemoteStepId: Digest256
    diffBuckets: seq[RatelessIbltBucket]
    peeled: seq[PeeledSymbolRecord]
    peeledSet: HashSet[RibltSymbol214]
    peeledFutureHeap: HeapQueue[EncoderHeapItem]
    nonZeroBuckets: int
    corruptFlag: bool

static:
  doAssert sizeof(RatelessIbltBucket) == RibltBucketWireBytes

func `<`(a, b: EncoderHeapItem): bool {.inline.} =
  if a.bucketIdx != b.bucketIdx: a.bucketIdx < b.bucketIdx
  else: a.symIdx < b.symIdx

func isRibltSha1Oid(key: Digest256): bool {.inline.} =
  for i in 0 ..< 12:
    if key[20 + i] != RibltSha1KeyMarker[i]:
      return false
  true

func isValidCanonicalGitPath*(raw: string): bool =
  ## Strict canonical Git relative path validation matching `planTreeRecipes`:
  ## non-empty (`1..65535` bytes), no leading/trailing `/`, no `//`, no NUL,
  ## no `.` or `..` or case-insensitive `.git` segments, `<= 256` components.
  if raw.len == 0 or raw.len > MaxWorkspacePathBytes:
    return false
  if raw[0] == '/' or raw[^1] == '/':
    return false
  var segCount = 1
  var segStart = 0
  for i in 0 .. raw.len:
    if i < raw.len and raw[i] == '\0':
      return false
    if i == raw.len or raw[i] == '/':
      let segLen = i - segStart
      if segLen == 0:
        return false
      if segLen == 1 and raw[segStart] == '.':
        return false
      if segLen == 2 and raw[segStart] == '.' and raw[segStart + 1] == '.':
        return false
      if segLen == 4 and
         toLowerAscii(raw[segStart]) == '.' and
         toLowerAscii(raw[segStart + 1]) == 'g' and
         toLowerAscii(raw[segStart + 2]) == 'i' and
         toLowerAscii(raw[segStart + 3]) == 't':
        return false
      if i < raw.len:
        inc segCount
        if segCount > MaxWorkspacePathDepth:
          return false
        segStart = i + 1
  true

func normalizeCanonicalGitPath*(raw: string, outPath: var string): bool =
  if not isValidCanonicalGitPath(raw):
    outPath = ""
    return false
  outPath = raw
  true

func modeToCode(kind: WorkspaceSyncEntryKind, mode: string, outCode: var uint8): bool {.inline.} =
  case kind
  of wsekMount:
    if mode.len != 0:
      return false
    outCode = 0'u8
    true
  of wsekLeaf:
    case mode
    of "100644": outCode = 1'u8; true
    of "100755": outCode = 2'u8; true
    of "120000": outCode = 3'u8; true
    of "160000": outCode = 4'u8; true
    else: false

func codeToMode(kind: WorkspaceSyncEntryKind, code: uint8, outMode: var string): bool {.inline.} =
  case kind
  of wsekMount:
    if code != 0'u8:
      return false
    outMode = ""
    true
  of wsekLeaf:
    case code
    of 1'u8: outMode = "100644"; true
    of 2'u8: outMode = "100755"; true
    of 3'u8: outMode = "120000"; true
    of 4'u8: outMode = "160000"; true
    else: false

func validateSyncEntry*(e: WorkspaceSyncEntry): bool =
  if not isValidCanonicalGitPath(e.path):
    return false
  var mc: uint8
  if not modeToCode(e.kind, e.mode, mc):
    return false
  if e.kind == wsekLeaf:
    if isRibltSha1Oid(e.targetId) != e.sha1Namespace:
      return false
  true

func ltHashForSyncEntry*(e: WorkspaceSyncEntry): LtHash1024 =
  case e.kind
  of wsekLeaf:
    ltHashForLeaf(e.sha1Namespace, e.mode, e.path, e.targetId)
  of wsekMount:
    ltHashForMount(e.sha1Namespace, e.path, e.targetId)

func toLtHashBatchItem(e: WorkspaceSyncEntry): LtHashBatchItem {.inline.} =
  LtHashBatchItem(isMount: e.kind == wsekMount, sha1Namespace: e.sha1Namespace,
                  mode: e.mode, path: e.path, target: e.targetId)

proc ltHashAccumulateSyncEntries*(acc: var LtHash1024, entries: openArray[WorkspaceSyncEntry],
                                  subtract: bool = false) =
  ## Adds (or subtracts) the hashes of `entries`, four at a time where possible.
  var i = 0
  while i + 4 <= entries.len:
    var items: array[4, LtHashBatchItem]
    var hashes: array[4, LtHash1024]
    for l in 0 ..< 4:
      items[l] = toLtHashBatchItem(entries[i + l])
    ltHash1024Batch4(items, hashes)
    for l in 0 ..< 4:
      if subtract: ltHashSubInPlace(acc, hashes[l])
      else: ltHashAddInPlace(acc, hashes[l])
    i += 4
  while i < entries.len:
    if subtract: ltHashSubInPlace(acc, ltHashForSyncEntry(entries[i]))
    else: ltHashAddInPlace(acc, ltHashForSyncEntry(entries[i]))
    inc i

func serializeSyncEntryRaw*(e: WorkspaceSyncEntry, outRaw: var seq[byte]): bool =
  ## Canonical byte layout: `1B kind + 1B ns + 1B modeCode + 2B pathLenBE + 32B targetId + pathBytes`.
  if not validateSyncEntry(e):
    return false
  var modeCode: uint8
  discard modeToCode(e.kind, e.mode, modeCode)
  let pLen = e.path.len
  outRaw = newSeq[byte](37 + pLen)
  outRaw[0] = uint8(ord(e.kind))
  outRaw[1] = if e.sha1Namespace: 1'u8 else: 0'u8
  outRaw[2] = modeCode
  outRaw[3] = byte((pLen shr 8) and 0xFF)
  outRaw[4] = byte(pLen and 0xFF)
  for i in 0 ..< 32:
    outRaw[5 + i] = e.targetId[i]
  for i in 0 ..< pLen:
    outRaw[37 + i] = byte(ord(e.path[i]))
  true

func deserializeSyncEntryRaw*(raw: openArray[byte], outEntry: var WorkspaceSyncEntry): bool =
  if raw.len < 38 or raw.len > 37 + MaxWorkspacePathBytes:
    return false
  if raw[0] > uint8(ord(high(WorkspaceSyncEntryKind))):
    return false
  if raw[1] > 1'u8:
    return false
  let kind = WorkspaceSyncEntryKind(raw[0])
  let sha1Ns = (raw[1] == 1'u8)
  var modeStr: string
  if not codeToMode(kind, raw[2], modeStr):
    return false
  let pLen = (int(raw[3]) shl 8) or int(raw[4])
  if 37 + pLen != raw.len:
    return false
  var tid: Digest256
  for i in 0 ..< 32:
    tid[i] = raw[5 + i]
  var pathStr = newString(pLen)
  for i in 0 ..< pLen:
    pathStr[i] = char(raw[37 + i])
  let candidate = WorkspaceSyncEntry(
    kind: kind,
    sha1Namespace: sha1Ns,
    mode: modeStr,
    path: pathStr,
    targetId: tid
  )
  if not validateSyncEntry(candidate):
    return false
  outEntry = candidate
  true

func computeEntryId16*(raw: openArray[byte]): array[16, byte] =
  var st = initShake128()
  st.absorbString("rocaos:iblt:eid:v1:")
  if raw.len > 0:
    st.absorb(raw)
  st.finalizeAbsorb()
  st.squeeze(result)

func computeSymbolChecksum128*(sym: RibltSymbol214): array[16, byte] =
  var st = initShake128()
  st.absorbString("rocaos:iblt:chk:v1:")
  st.absorb(sym)
  st.finalizeAbsorb()
  st.squeeze(result)

func splitEntryIntoSymbols*(e: WorkspaceSyncEntry, outSymbols: var seq[RibltSymbol214]): bool =
  var raw: seq[byte]
  if not serializeSyncEntryRaw(e, raw):
    return false
  let eid = computeEntryId16(raw)
  let totalChunks = max(1, (raw.len + RibltChunkPayloadBytes - 1) div RibltChunkPayloadBytes)
  outSymbols = newSeq[RibltSymbol214](totalChunks)
  for cIdx in 0 ..< totalChunks:
    let off = cIdx * RibltChunkPayloadBytes
    let cLen = min(RibltChunkPayloadBytes, raw.len - off)
    var sym: RibltSymbol214
    for i in 0 ..< 16:
      sym[i] = eid[i]
    sym[16] = byte((cIdx shr 8) and 0xFF)
    sym[17] = byte(cIdx and 0xFF)
    sym[18] = byte((totalChunks shr 8) and 0xFF)
    sym[19] = byte(totalChunks and 0xFF)
    sym[20] = byte(cLen)
    sym[21] = 0'u8
    for i in 0 ..< cLen:
      sym[22 + i] = raw[off + i]
    outSymbols[cIdx] = sym
  true

func isValidChunkSymbolHeader(sym: RibltSymbol214,
                              outEid: var array[16, byte],
                              outChunkIdx, outTotalChunks, outChunkLen: var int): bool {.inline.} =
  if sym[21] != 0'u8:
    return false
  let cIdx = (int(sym[16]) shl 8) or int(sym[17])
  let tot = (int(sym[18]) shl 8) or int(sym[19])
  let cLen = int(sym[20])
  const MaxChunks = (37 + MaxWorkspacePathBytes + RibltChunkPayloadBytes - 1) div RibltChunkPayloadBytes
  if tot < 1 or tot > MaxChunks or cIdx < 0 or cIdx >= tot:
    return false
  if cLen < 1 or cLen > RibltChunkPayloadBytes:
    return false
  if cIdx + 1 < tot and cLen != RibltChunkPayloadBytes:
    return false
  for i in (22 + cLen) ..< RibltSymbolBytes:
    if sym[i] != 0'u8:
      return false
  for i in 0 ..< 16:
    outEid[i] = sym[i]
  outChunkIdx = cIdx
  outTotalChunks = tot
  outChunkLen = cLen
  true

# ---------------------------------------------------------------------------
# Pure-Integer `isqrt64` & Yang et al. ($C = 2.0$) Rateless Bucket Sequence
# ---------------------------------------------------------------------------

func isqrt64*(n: uint64): uint64 {.inline.} =
  ## Exact floor integer square root `floor(sqrt(n))` for all `n in 0 .. 2^64 - 1` (zero floats, zero overflow).
  if n < 2'u64:
    return n
  let shift = if (n shr 32) == 0'u64: 16'u64 else: 32'u64
  var x = 1'u64 shl shift
  var y = (x + (n div x)) shr 1
  while y < x:
    x = y
    y = (x + (n div x)) shr 1
  x

func initSymbolBucketStream*(sym: RibltSymbol214): SymbolBucketStream =
  result.xof = initShake128()
  result.xof.absorbString("rocaos:riblt:v1:")
  result.xof.absorb(sym)
  result.xof.finalizeAbsorb()
  result.started = false
  result.curIdx = 0

func nextBucketIndex*(stream: var SymbolBucketStream): int {.inline.} =
  if not stream.started:
    stream.started = true
    stream.curIdx = 0
    return 0
  let icur = stream.curIdx
  if icur > MaxRatelessBuckets:
    stream.curIdx = MaxRatelessBuckets + 1
    return stream.curIdx
  let u64 = stream.xof.squeezeU64LE()
  let s = max(1'u64, isqrt64(u64))
  let num = (uint64(2 * icur + 3) shl 32) + (s - 1'u64)
  let rawNext = num div (2'u64 * s)
  let clamped = min(rawNext, uint64(MaxRatelessBuckets + 1))
  let inext = max(icur + 1, int(clamped))
  stream.curIdx = inext
  inext

{.push checks: off.}
func applySymbolToBucket(b: var RatelessIbltBucket, sign: int32,
                         chk: array[16, byte], sym: RibltSymbol214) {.inline.} =
  b.count = cast[int32](cast[uint32](b.count) + cast[uint32](sign))
  for i in 0 ..< 16:
    b.checksum128[i] = b.checksum128[i] xor chk[i]
  for i in 0 ..< RibltSymbolBytes:
    b.symbolXor[i] = b.symbolXor[i] xor sym[i]

func subtractBuckets*(remoteB, localB: RatelessIbltBucket): RatelessIbltBucket {.inline.} =
  result.count = cast[int32](cast[uint32](remoteB.count) - cast[uint32](localB.count))
  for i in 0 ..< 16:
    result.checksum128[i] = remoteB.checksum128[i] xor localB.checksum128[i]
  for i in 0 ..< RibltSymbolBytes:
    result.symbolXor[i] = remoteB.symbolXor[i] xor localB.symbolXor[i]

func isBucketZero*(b: RatelessIbltBucket): bool {.inline.} =
  if b.count != 0'i32:
    return false
  for i in 0 ..< 16:
    if b.checksum128[i] != 0'u8:
      return false
  for i in 0 ..< RibltSymbolBytes:
    if b.symbolXor[i] != 0'u8:
      return false
  true
{.pop.}

func isBucketPureSingleton*(b: RatelessIbltBucket): bool {.inline.} =
  if b.count != 1'i32 and b.count != -1'i32:
    return false
  var eid: array[16, byte]
  var cIdx, tot, cLen: int
  if not isValidChunkSymbolHeader(b.symbolXor, eid, cIdx, tot, cLen):
    return false
  computeSymbolChecksum128(b.symbolXor) == b.checksum128

func recommendedRatelessBuckets*(expectedDiffSymbols: int): int {.inline.} =
  ## Safe 1-RTT bucket count (`~1.35 * Delta` asymptotic threshold + finite-tail margin).
  max(16, expectedDiffSymbols * 3 + 16)

# ---------------------------------------------------------------------------
# Batch 1-RTT Sketch Encoder & `"RIB1"` Wire Serialization
# ---------------------------------------------------------------------------

proc expandEntriesToUniqueSymbols(entries: openArray[WorkspaceSyncEntry],
                                  outSymbols: var seq[RibltSymbol214]): bool =
  outSymbols = @[]
  var seenRaw = initHashSet[string]()
  for e in entries:
    var raw: seq[byte]
    if not serializeSyncEntryRaw(e, raw):
      return false
    var key = newString(raw.len)
    for i, b in raw: key[i] = char(b)
    if key in seenRaw:
      return false ## Duplicate entry in set!
    seenRaw.incl(key)
    var syms: seq[RibltSymbol214]
    if not splitEntryIntoSymbols(e, syms):
      return false
    for s in syms:
      outSymbols.add(s)
  true

proc encodeRatelessSketch*(entries: openArray[WorkspaceSyncEntry],
                           numBuckets: int): seq[RatelessIbltBucket] =
  doAssert numBuckets >= 1 and numBuckets <= MaxRatelessBuckets
  result = newSeq[RatelessIbltBucket](numBuckets)
  var symbols: seq[RibltSymbol214]
  let ok = expandEntriesToUniqueSymbols(entries, symbols)
  doAssert ok, "Invalid or duplicate WorkspaceSyncEntry passed to encodeRatelessSketch"
  for sym in symbols:
    let chk = computeSymbolChecksum128(sym)
    var stream = initSymbolBucketStream(sym)
    var bIdx = stream.nextBucketIndex()
    while bIdx < numBuckets:
      applySymbolToBucket(result[bIdx], 1'i32, chk, sym)
      bIdx = stream.nextBucketIndex()

# ---------------------------------------------------------------------------
# Incremental 128-bucket prefix
# ---------------------------------------------------------------------------

proc updateRatelessPrefix*(prefix: var RatelessPrefix128, entry: WorkspaceSyncEntry, sign: int32) =
  ## Adds (`sign = 1`) or removes (`sign = -1`) one entry. Costs one hashing pass over the entry's
  ## symbols, independent of the set size. The caller keeps the set duplicate-free.
  var symbols: seq[RibltSymbol214]
  let ok = splitEntryIntoSymbols(entry, symbols)
  doAssert ok, "Invalid WorkspaceSyncEntry passed to updateRatelessPrefix"
  for sym in symbols:
    let chk = computeSymbolChecksum128(sym)
    var stream = initSymbolBucketStream(sym)
    var bIdx = stream.nextBucketIndex()
    while bIdx < RatelessPrefixBuckets:
      applySymbolToBucket(prefix[bIdx], sign, chk, sym)
      bIdx = stream.nextBucketIndex()

{.push checks: off.}
proc combineRatelessPrefix3Way*(dst: var RatelessPrefix128, base, branchA, branchB: RatelessPrefix128) =
  ## `A + B - base`, the sketch of a disjoint 3-way merge. `dst` may alias an operand.
  for i in 0 ..< RatelessPrefixBuckets:
    let (o, a, b) = (base[i], branchA[i], branchB[i])
    dst[i].count = cast[int32](cast[uint32](a.count) + cast[uint32](b.count) - cast[uint32](o.count))
    for k in 0 ..< 16:
      dst[i].checksum128[k] = a.checksum128[k] xor b.checksum128[k] xor o.checksum128[k]
    for k in 0 ..< RibltSymbolBytes:
      dst[i].symbolXor[k] = a.symbolXor[k] xor b.symbolXor[k] xor o.symbolXor[k]
{.pop.}

func putU32BE(dst: var openArray[byte], off: int, v: uint32) {.inline.} =
  dst[off]     = byte((v shr 24) and 0xFF'u32)
  dst[off + 1] = byte((v shr 16) and 0xFF'u32)
  dst[off + 2] = byte((v shr 8) and 0xFF'u32)
  dst[off + 3] = byte(v and 0xFF'u32)

func getU32BE(src: openArray[byte], off: int): uint32 {.inline.} =
  (uint32(src[off]) shl 24) or
  (uint32(src[off + 1]) shl 16) or
  (uint32(src[off + 2]) shl 8) or
  uint32(src[off + 3])

func computeWireTag16(payload: openArray[byte]): array[16, byte] =
  let d = sha256Digest(payload)
  for i in 0 ..< 16:
    result[i] = d[i]

func serializeRatelessSketch*(buckets: openArray[RatelessIbltBucket],
                              senderStepId: Digest256): seq[byte] =
  ## Wire layout (`"RIB1"`):
  ##   4B magic `"RIB1"` + 4B `numBuckets` BE + 32B `senderStepId` +
  ##   `numBuckets * 236`B (`4B countBE + 16B checksum128 + 214B symbolXor + 2B zeroPad`) +
  ##   16B SHA-256 trailer tag.
  doAssert buckets.len >= 1 and buckets.len <= MaxRatelessBuckets
  let totalLen = RibltWireHeaderBytes + buckets.len * RibltBucketWireBytes + RibltWireTagBytes
  result = newSeq[byte](totalLen)
  for i in 0 ..< 4:
    result[i] = byte(ord(RibltWireMagic[i]))
  putU32BE(result, 4, uint32(buckets.len))
  for i in 0 ..< 32:
    result[8 + i] = senderStepId[i]
  var off = RibltWireHeaderBytes
  for b in buckets:
    putU32BE(result, off, cast[uint32](b.count))
    for i in 0 ..< 16:
      result[off + 4 + i] = b.checksum128[i]
    for i in 0 ..< RibltSymbolBytes:
      result[off + 20 + i] = b.symbolXor[i]
    result[off + 234] = 0'u8
    result[off + 235] = 0'u8
    off += RibltBucketWireBytes
  let tag = computeWireTag16(result.toOpenArray(0, off - 1))
  for i in 0 ..< 16:
    result[off + i] = tag[i]

func deserializeRatelessSketch*(wire: openArray[byte],
                                outBuckets: var seq[RatelessIbltBucket],
                                outSenderStepId: var Digest256): bool =
  if wire.len < RibltWireHeaderBytes + RibltBucketWireBytes + RibltWireTagBytes:
    return false
  for i in 0 ..< 4:
    if wire[i] != byte(ord(RibltWireMagic[i])):
      return false
  let payloadEnd = wire.len - RibltWireTagBytes
  let expectedTag = computeWireTag16(wire.toOpenArray(0, payloadEnd - 1))
  for i in 0 ..< 16:
    if wire[payloadEnd + i] != expectedTag[i]:
      return false
  let cntU32 = getU32BE(wire, 4)
  if cntU32 == 0'u32 or cntU32 > uint32(MaxRatelessBuckets):
    return false
  let cnt = int(cntU32)
  if uint64(RibltWireHeaderBytes) + uint64(cnt) * uint64(RibltBucketWireBytes) != uint64(payloadEnd):
    return false
  for i in 0 ..< 32:
    outSenderStepId[i] = wire[8 + i]
  var tmp = newSeq[RatelessIbltBucket](cnt)
  var off = RibltWireHeaderBytes
  for idx in 0 ..< cnt:
    if wire[off + 234] != 0'u8 or wire[off + 235] != 0'u8:
      return false
    tmp[idx].count = cast[int32](getU32BE(wire, off))
    for i in 0 ..< 16:
      tmp[idx].checksum128[i] = wire[off + 4 + i]
    for i in 0 ..< RibltSymbolBytes:
      tmp[idx].symbolXor[i] = wire[off + 20 + i]
    off += RibltBucketWireBytes
  outBuckets = tmp
  true

# ---------------------------------------------------------------------------
# Reassembly + `LtHash1024` Cryptographic Verification Helper
# ---------------------------------------------------------------------------

func syncEntryKeyString(e: WorkspaceSyncEntry): string =
  var raw: seq[byte]
  let ok = serializeSyncEntryRaw(e, raw)
  doAssert ok
  result = newString(raw.len)
  for i, b in raw:
    result[i] = char(b)

func syncEntryCmp(a, b: WorkspaceSyncEntry): int =
  let c = cmp(a.path, b.path)
  if c != 0: return c
  cmp(ord(a.kind), ord(b.kind))

proc reassembleAndVerifyPeeled(peeled: openArray[tuple[sym: RibltSymbol214, sign: int32]],
                               localEntryKeys: HashSet[string],
                               localLtHash: LtHash1024,
                               sha1Namespace: bool,
                               hasRemoteStepId: bool,
                               remoteStepId: Digest256,
                               bucketsUsed: int): ReconcileResult =
  type ChunkGroup = object
    sign: int32
    totalChunks: int
    chunks: Table[int, seq[byte]]

  var groups = initTable[array[16, byte], ChunkGroup]()
  for item in peeled:
    var eid: array[16, byte]
    var cIdx, tot, cLen: int
    if not isValidChunkSymbolHeader(item.sym, eid, cIdx, tot, cLen):
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: bucketsUsed,
        err: "Peeled symbol failed chunk header validation"
      )
    var slice = newSeq[byte](cLen)
    for i in 0 ..< cLen:
      slice[i] = item.sym[22 + i]
    if eid notin groups:
      var g = ChunkGroup(sign: item.sign, totalChunks: tot, chunks: initTable[int, seq[byte]]())
      g.chunks[cIdx] = slice
      groups[eid] = g
    else:
      if groups[eid].sign != item.sign or groups[eid].totalChunks != tot or
         cIdx in groups[eid].chunks:
        return ReconcileResult(
          status: rsCorruptSketch,
          bucketsUsed: bucketsUsed,
          err: "Inconsistent or duplicate multi-chunk entry in peeled sketch"
        )
      groups[eid].chunks[cIdx] = slice

  var remoteOnly: seq[WorkspaceSyncEntry]
  var localOnly: seq[WorkspaceSyncEntry]
  var seenRemotePaths = initHashSet[string]()
  var seenLocalPaths = initHashSet[string]()

  for eid, g in groups:
    if g.chunks.len != g.totalChunks:
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: bucketsUsed,
        err: "Incomplete multi-chunk entry after peeling all buckets"
      )
    var raw: seq[byte]
    for cIdx in 0 ..< g.totalChunks:
      if cIdx notin g.chunks:
        return ReconcileResult(
          status: rsCorruptSketch,
          bucketsUsed: bucketsUsed,
          err: "Missing chunk index in reassembled entry"
        )
      raw.add(g.chunks[cIdx])
    if computeEntryId16(raw) != eid:
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: bucketsUsed,
        err: "Reassembled entry failed entryId16 SHAKE128 verification"
      )
    var entry: WorkspaceSyncEntry
    if not deserializeSyncEntryRaw(raw, entry):
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: bucketsUsed,
        err: "Reassembled entry failed canonical WorkspaceSyncEntry decoding"
      )
    if entry.sha1Namespace != sha1Namespace:
      return ReconcileResult(
        status: rsLtHashMismatch,
        bucketsUsed: bucketsUsed,
        err: "Peeled entry hash namespace mismatches local workspace namespace"
      )
    var rawKey = newString(raw.len)
    for i, b in raw: rawKey[i] = char(b)

    if g.sign == 1'i32:
      if rawKey in localEntryKeys or entry.path in seenRemotePaths:
        return ReconcileResult(
          status: rsLtHashMismatch,
          bucketsUsed: bucketsUsed,
          err: "Byzantine/poisoned remoteOnly entry collides with existing local or duplicate entry"
        )
      seenRemotePaths.incl(entry.path)
      remoteOnly.add(entry)
    elif g.sign == -1'i32:
      if rawKey notin localEntryKeys or entry.path in seenLocalPaths:
        return ReconcileResult(
          status: rsLtHashMismatch,
          bucketsUsed: bucketsUsed,
          err: "Byzantine/poisoned localOnly entry is absent from local workspace"
        )
      seenLocalPaths.incl(entry.path)
      localOnly.add(entry)
    else:
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: bucketsUsed,
        err: "Invalid peeled sign"
      )

  remoteOnly.sort(syncEntryCmp)
  localOnly.sort(syncEntryCmp)

  var candidateLt = localLtHash
  ltHashAccumulateSyncEntries(candidateLt, remoteOnly)
  ltHashAccumulateSyncEntries(candidateLt, localOnly, subtract = true)
  let candidateStepId = ltHashStepId(candidateLt)

  if hasRemoteStepId and candidateStepId != remoteStepId:
    return ReconcileResult(
      status: rsLtHashMismatch,
      bucketsUsed: bucketsUsed,
      err: "LtHash1024 step commitment mismatch (poisoned or Byzantine sketch)"
    )

  ReconcileResult(
    status: rsOk,
    remoteOnly: remoteOnly,
    localOnly: localOnly,
    verifiedRemoteLtHash: candidateLt,
    verifiedRemoteStepId: candidateStepId,
    bucketsUsed: bucketsUsed,
    err: ""
  )

# ---------------------------------------------------------------------------
# Streaming `RatelessEncoder` & `RatelessDecoder`
# ---------------------------------------------------------------------------

proc initRatelessEncoder*(entries: openArray[WorkspaceSyncEntry]): RatelessEncoder =
  var syms: seq[RibltSymbol214]
  let ok = expandEntriesToUniqueSymbols(entries, syms)
  doAssert ok, "Invalid or duplicate WorkspaceSyncEntry passed to initRatelessEncoder"
  result.symbols = syms
  result.checksums = newSeq[array[16, byte]](syms.len)
  result.streams = newSeq[SymbolBucketStream](syms.len)
  result.heap = initHeapQueue[EncoderHeapItem]()
  result.nextEmitIdx = 0
  for i, sym in syms:
    result.checksums[i] = computeSymbolChecksum128(sym)
    result.streams[i] = initSymbolBucketStream(sym)
    let firstB = result.streams[i].nextBucketIndex()
    result.heap.push(EncoderHeapItem(bucketIdx: firstB, symIdx: i))

proc nextBucket*(enc: var RatelessEncoder): RatelessIbltBucket =
  let targetIdx = enc.nextEmitIdx
  inc enc.nextEmitIdx
  while enc.heap.len > 0 and enc.heap[0].bucketIdx == targetIdx:
    let item = enc.heap.pop()
    let sIdx = item.symIdx
    applySymbolToBucket(result, 1'i32, enc.checksums[sIdx], enc.symbols[sIdx])
    let nxt = enc.streams[sIdx].nextBucketIndex()
    if nxt <= MaxRatelessBuckets:
      enc.heap.push(EncoderHeapItem(bucketIdx: nxt, symIdx: sIdx))

proc initRatelessDecoder*(localEntries: openArray[WorkspaceSyncEntry],
                          localLtHash: LtHash1024,
                          sha1Namespace: bool,
                          expectedRemoteStepId: Digest256,
                          verifyStepId: bool = true): RatelessDecoder =
  result.localEnc = initRatelessEncoder(localEntries)
  result.localEntryKeys = initHashSet[string]()
  for e in localEntries:
    result.localEntryKeys.incl(syncEntryKeyString(e))
  result.localLtHash = localLtHash
  result.sha1Namespace = sha1Namespace
  result.hasExpectedRemoteStepId = verifyStepId
  result.expectedRemoteStepId = expectedRemoteStepId
  result.peeledSet = initHashSet[RibltSymbol214]()
  result.peeledFutureHeap = initHeapQueue[EncoderHeapItem]()
  result.nonZeroBuckets = 0
  result.corruptFlag = false

proc ingestRemoteBucket*(dec: var RatelessDecoder, remoteBucket: RatelessIbltBucket) =
  let idx = dec.diffBuckets.len
  if idx >= MaxRatelessBuckets:
    dec.corruptFlag = true
    return
  let localB = dec.localEnc.nextBucket()
  var diff = subtractBuckets(remoteBucket, localB)

  # Cancel any previously peeled symbols whose stream maps to `idx`
  while dec.peeledFutureHeap.len > 0 and dec.peeledFutureHeap[0].bucketIdx == idx:
    let item = dec.peeledFutureHeap.pop()
    let pIdx = item.symIdx
    applySymbolToBucket(diff, -dec.peeled[pIdx].sign, dec.peeled[pIdx].chk, dec.peeled[pIdx].sym)
    let nxt = dec.peeled[pIdx].stream.nextBucketIndex()
    if nxt <= MaxRatelessBuckets:
      dec.peeledFutureHeap.push(EncoderHeapItem(bucketIdx: nxt, symIdx: pIdx))

  let wasNonZero = not isBucketZero(diff)
  dec.diffBuckets.add(diff)
  if wasNonZero:
    inc dec.nonZeroBuckets

  var peelQueue: seq[int]
  if isBucketPureSingleton(diff):
    peelQueue.add(idx)

  let maxBucketIdx = dec.diffBuckets.high
  var qHead = 0
  while qHead < peelQueue.len:
    let bIdx = peelQueue[qHead]
    inc qHead
    let curB = dec.diffBuckets[bIdx]
    if not isBucketPureSingleton(curB):
      continue
    let sym = curB.symbolXor
    let sign = curB.count
    let chk = curB.checksum128
    if sym in dec.peeledSet:
      dec.corruptFlag = true
      return
    dec.peeledSet.incl(sym)

    var stream = initSymbolBucketStream(sym)
    var mappedIdx = stream.nextBucketIndex()
    while mappedIdx <= maxBucketIdx:
      let beforeZero = isBucketZero(dec.diffBuckets[mappedIdx])
      applySymbolToBucket(dec.diffBuckets[mappedIdx], -sign, chk, sym)
      let afterZero = isBucketZero(dec.diffBuckets[mappedIdx])
      if beforeZero and not afterZero:
        inc dec.nonZeroBuckets
      elif (not beforeZero) and afterZero:
        dec dec.nonZeroBuckets
      if isBucketPureSingleton(dec.diffBuckets[mappedIdx]):
        peelQueue.add(mappedIdx)
      mappedIdx = stream.nextBucketIndex()

    if not isBucketZero(dec.diffBuckets[bIdx]):
      dec.corruptFlag = true
      return

    let pIdx = dec.peeled.len
    dec.peeled.add(PeeledSymbolRecord(sym: sym, chk: chk, sign: sign, stream: stream))
    if mappedIdx <= MaxRatelessBuckets:
      dec.peeledFutureHeap.push(EncoderHeapItem(bucketIdx: mappedIdx, symIdx: pIdx))

func canFinalize*(dec: RatelessDecoder): bool {.inline.} =
  (not dec.corruptFlag) and dec.diffBuckets.len > 0 and dec.nonZeroBuckets == 0

proc finalizeReconcile*(dec: RatelessDecoder): ReconcileResult =
  if dec.corruptFlag:
    return ReconcileResult(
      status: rsCorruptSketch,
      bucketsUsed: dec.diffBuckets.len,
      err: "Corrupt or duplicate singleton cycle during Rateless IBLT peeling"
    )
  if dec.diffBuckets.len == 0:
    return ReconcileResult(
      status: rsCorruptSketch,
      bucketsUsed: 0,
      err: "Empty Rateless IBLT sketch"
    )
  if dec.nonZeroBuckets != 0:
    return ReconcileResult(
      status: rsNeedMoreBuckets,
      bucketsUsed: dec.diffBuckets.len,
      err: "Rateless IBLT peeling incomplete (" & $dec.nonZeroBuckets & " non-zero buckets remain)"
    )
  var pairs = newSeq[tuple[sym: RibltSymbol214, sign: int32]](dec.peeled.len)
  for i, p in dec.peeled:
    pairs[i] = (p.sym, p.sign)
  reassembleAndVerifyPeeled(
    peeled = pairs,
    localEntryKeys = dec.localEntryKeys,
    localLtHash = dec.localLtHash,
    sha1Namespace = dec.sha1Namespace,
    hasRemoteStepId = dec.hasExpectedRemoteStepId,
    remoteStepId = dec.expectedRemoteStepId,
    bucketsUsed = dec.diffBuckets.len
  )

# ---------------------------------------------------------------------------
# Fast 1-RTT Batch Reconciler (`reconcileRatelessSketch` & Wire Helper)
# ---------------------------------------------------------------------------

proc reconcileRatelessSketch*(localEntries: openArray[WorkspaceSyncEntry],
                              localLtHash: LtHash1024,
                              sha1Namespace: bool,
                              remoteBuckets: openArray[RatelessIbltBucket],
                              remoteStepId: Digest256): ReconcileResult =
  if remoteBuckets.len == 0 or remoteBuckets.len > MaxRatelessBuckets:
    return ReconcileResult(
      status: rsCorruptSketch,
      bucketsUsed: remoteBuckets.len,
      err: "Invalid Rateless IBLT bucket count"
    )
  var localEntryKeys = initHashSet[string](max(16, localEntries.len * 2))
  for e in localEntries:
    if e.sha1Namespace != sha1Namespace or not validateSyncEntry(e):
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: remoteBuckets.len,
        err: "Invalid local WorkspaceSyncEntry"
      )
    localEntryKeys.incl(syncEntryKeyString(e))

  let numBuckets = remoteBuckets.len
  let localBuckets = encodeRatelessSketch(localEntries, numBuckets)
  var diff = newSeq[RatelessIbltBucket](numBuckets)
  var peelQueue: seq[int]
  var nonZero = 0
  for i in 0 ..< numBuckets:
    diff[i] = subtractBuckets(remoteBuckets[i], localBuckets[i])
    if not isBucketZero(diff[i]):
      inc nonZero
      if isBucketPureSingleton(diff[i]):
        peelQueue.add(i)

  var peeledPairs: seq[tuple[sym: RibltSymbol214, sign: int32]]
  var peeledSet = initHashSet[RibltSymbol214]()
  var qHead = 0
  while qHead < peelQueue.len:
    let bIdx = peelQueue[qHead]
    inc qHead
    let curB = diff[bIdx]
    if not isBucketPureSingleton(curB):
      continue
    let sym = curB.symbolXor
    let sign = curB.count
    let chk = curB.checksum128
    if sym in peeledSet:
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: numBuckets,
        err: "Duplicate symbol cycle during Rateless IBLT peeling"
      )
    peeledSet.incl(sym)
    peeledPairs.add((sym, sign))

    var stream = initSymbolBucketStream(sym)
    var mIdx = stream.nextBucketIndex()
    while mIdx < numBuckets:
      let beforeZero = isBucketZero(diff[mIdx])
      applySymbolToBucket(diff[mIdx], -sign, chk, sym)
      let afterZero = isBucketZero(diff[mIdx])
      if beforeZero and not afterZero:
        inc nonZero
      elif (not beforeZero) and afterZero:
        dec nonZero
      if isBucketPureSingleton(diff[mIdx]):
        peelQueue.add(mIdx)
      mIdx = stream.nextBucketIndex()

    if not isBucketZero(diff[bIdx]):
      return ReconcileResult(
        status: rsCorruptSketch,
        bucketsUsed: numBuckets,
        err: "Forged out-of-position singleton bucket did not self-cancel during Rateless IBLT peel"
      )

  if nonZero != 0:
    return ReconcileResult(
      status: rsNeedMoreBuckets,
      bucketsUsed: numBuckets,
      err: "Rateless IBLT peeling requires more buckets (" & $nonZero & " non-zero buckets remain)"
    )

  reassembleAndVerifyPeeled(
    peeled = peeledPairs,
    localEntryKeys = localEntryKeys,
    localLtHash = localLtHash,
    sha1Namespace = sha1Namespace,
    hasRemoteStepId = true,
    remoteStepId = remoteStepId,
    bucketsUsed = numBuckets
  )

proc reconcileRatelessWireSketch*(localEntries: openArray[WorkspaceSyncEntry],
                                  localLtHash: LtHash1024,
                                  sha1Namespace: bool,
                                  remoteWireBytes: openArray[byte]): ReconcileResult =
  var remoteBuckets: seq[RatelessIbltBucket]
  var remoteStepId: Digest256
  if not deserializeRatelessSketch(remoteWireBytes, remoteBuckets, remoteStepId):
    return ReconcileResult(
      status: rsCorruptSketch,
      bucketsUsed: 0,
      err: "Malformed or checksum-invalid RIB1 Rateless IBLT wire sketch"
    )
  reconcileRatelessSketch(localEntries, localLtHash, sha1Namespace, remoteBuckets, remoteStepId)

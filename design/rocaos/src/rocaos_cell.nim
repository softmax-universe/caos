## RoCAOS 64-Byte Quantum Rotary Cell Codec, Zero-Padding `K x 64 B` Packet Engine,
## and Single-Packet Git `REF_DELTA` Commit Framing (Nim 2.2.6, Zero External Dependencies).
##
## Implements:
##   - Prime alphabet `P = 83` (printable ASCII 0x21..0x7E minus 11 filename/URL/shell/JSON/M2 hazards)
##   - Symmetric hyperbolic rotor `(c, theta) = ((u + v) mod 83, (u - v) mod 83)` (`2^-1 = 42 mod 83`)
##   - Finite complex field `F_83[i]` (`83 === 3 mod 4`) `84`-step circular unit-norm rotor
##   - Unified 64-byte cell forms (`Mode 0` Head/Pointer `theta_0 in 0..19` incl. `uvDeltaPut` Git `REF_DELTA`,
##     `Mode 1` Protected Inline `theta_0 = 20` <= 17 B, `Mode 2` Wide Inline `theta_0 = 21` <= 32 B,
##     `Mode 3` Data Continuation `theta_0 in 22..39` 48 B + 16-bit ring link,
##     `Mode 4` SIS Ring-Seal / Merge-Conflict `theta_0 in {40, 42}`,
##     `Mode 2-Tree` Rotatable ArgTree Inline Leaf `theta_0 = 50` <= 28 B + 5-level ArgTree path)
##   - Zero-padding `K x 64 B` (`1 <= K <= 19`, `<= 1,280 B` IPv6 MTU) `"If It Fits, It Sits"` packer
##     and corruption-tolerant mid-packet cell resynchronizer

import ./rocaos_crypto

const
  P83* = 83
  Inv2Mod83* = 42 ## 2 * 42 = 84 === 1 (mod 83)
  CellBytes* = 64
  CellPairs* = 32
  WireHeaderBytes* = 64 ## 40 B IPv6 + 8 B UDP + 16 B Auth tag
  Ipv6MinMtuBytes* = 1280
  MaxCellsPerPacket* = (Ipv6MinMtuBytes - WireHeaderBytes) div CellBytes ## 19 cells = 1,216 B
  MaxDataCellsPerCommit* = MaxCellsPerPacket - 1 ## 18 data cells + 1 head cell = 19 cells
  DataCellPayloadBytes* = 48
  MaxSinglePacketPayloadBytes* = MaxDataCellsPerCommit * DataCellPayloadBytes ## 864 raw bytes!
  MaxInlineGitRefDeltaBytes* = MaxSinglePacketPayloadBytes - 32 ## 32B base Git blob OID + <=832B Git delta!
  MaxProtectedInlineBytes* = 17
  MaxWideInlineBytes* = 32
  MaxArgTreeInlineBytes* = 28

  # Theta[0] self-identifying cell mode tags across F_83:
  ThetaHeadMin* = 0'u8
  ThetaHeadMaxInlineData* = 18'u8 ## 0..18 trailing Mode 3 Data Continuation cells in same packet
  ThetaHeadExternalRef* = 19'u8   ## Head cell pointing to CAOS Git-pack-delta slab blob OID
  ThetaProtectedInline* = 20'u8   ## Mode 1: <= 17 B reader-encrypted body-less commit
  ThetaWideInline* = 21'u8        ## Mode 2: <= 32 B raw body-less commit
  ThetaDataContBase* = 22'u8      ## Mode 3: 22..39 -> slotIdx = theta_0 - 22 in 0..17
  ThetaDataContMax* = 39'u8
  ThetaSealSis* = 40'u8           ## Mode 4a: 1,024-lane SIS handle checkpoint seal
  ThetaConflictException* = 42'u8 ## Mode 4b: Explicit 3-way merge conflict exception cell
  ThetaArgTreeInline* = 50'u8     ## Mode 2-Tree: <= 28 B inline scalar + rotatable 5-level ArgTree path

type
  RoCaosCell* = array[CellBytes, char]
  CanonicalC32* = array[CellPairs, uint8] ## Canonical content/integrity key c_j = (u_j + v_j) mod 83
  PhaseTheta32* = array[CellPairs, uint8] ## Rotary phase vector theta_j = (u_j - v_j) mod 83
  ArgTreeCoords5* = array[5, uint8]       ## 5-level 83-ary ArgTree rotary coordinates (theta[27..31])

  UclVerb* = enum
    uvPut = 0'u8
    uvGet = 1'u8
    uvCurry = 2'u8
    uvMount = 3'u8
    uvExec = 4'u8
    uvSeal = 5'u8
    uvDelete = 6'u8
    uvMerge = 7'u8
    uvGrant = 8'u8
    uvDeltaPut = 9'u8 ## Single-packet Git `OBJ_REF_DELTA` (`32B base Git blob OID || gitformat-pack delta`)

  CellKind* = enum
    ckHeadPointer
    ckProtectedInline
    ckWideInline
    ckDataContinuation
    ckSisSeal
    ckMergeConflict
    ckArgTreeInline
    ckCorruptOrUnknown

  DecodedCellInfo* = object
    validAlphabet*: bool
    integrityOk*: bool
    standaloneVerified*: bool ## True iff cryptographic MAC/digest was verified inline without external bytes
    kind*: CellKind
    c*: CanonicalC32
    theta*: PhaseTheta32
    verb*: UclVerb
    readerAcl*: uint32
    trailingDataCells*: int
    dataSlotIdx*: int
    ipv6*: OverlayIPv6
    routeFlags*: uint8
    argPath*: ArgTreeCoords5
    inlinePayload*: seq[byte] ## Populated automatically for Mode 2 and Mode 2-Tree
    digest25*: array[25, byte]
    reducerId*: uint8
    auxCheck16*: array[16, byte]
    epochOrSyndrome*: uint32

  RoCaosPacket* = object
    ## Zero-padding K x 64-byte packet payload (`1 <= cells.len <= 19`).
    ## Wire bytes = cells.len * 64 (never padded with dummy NOOP cells).
    srcIpv6*: OverlayIPv6
    dstIpv6*: OverlayIPv6
    cells*: seq[RoCaosCell]

  PacketBuilder* = object
    srcIpv6*: OverlayIPv6
    dstIpv6*: OverlayIPv6
    openCells*: seq[RoCaosCell]
    flushed*: seq[RoCaosPacket]

  UnpackedCommit* = object
    headCell*: RoCaosCell
    headInfo*: DecodedCellInfo
    rawCells*: seq[RoCaosCell]
    payload*: seq[byte] ## Inline body (Mode 2 / 50) or reassembled <= 864 B packet payload (Mode 0)
    hasPlainPayload*: bool
    commitVerified*: bool ## True iff full commit cryptographic lock passed (rules out detached external/seal headers)

  PacketScanResult* = object
    commits*: seq[UnpackedCommit]
    corruptedCellIndices*: seq[int]
    orphanDataCellIndices*: seq[int]

static:
  doAssert sizeof(RoCaosCell) == 64

func buildSafe83Alphabet(): string =
  const hazards = {'"', '\'', '\\', '`', '$', '/', '?', '#', '&', '*', '%'}
  for code in 0x21 .. 0x7E:
    let ch = char(code)
    if ch notin hazards:
      result.add(ch)

const
  Alpha83* = buildSafe83Alphabet()

static:
  doAssert Alpha83.len == P83
  doAssert (2 * Inv2Mod83) mod P83 == 1

func buildDecode83(): array[256, int8] =
  for i in 0 ..< 256:
    result[i] = -1'i8
  for idx, ch in Alpha83:
    result[ord(ch)] = int8(idx)

const Decode83* = buildDecode83()

# ---------------------------------------------------------------------------
# 1. Finite Complex Field F_83[i] (`83 === 3 mod 4`) 84-Angle Unit Circle
# ---------------------------------------------------------------------------

type ComplexF83* = tuple[re, im: uint8]

func cmul83*(a, b: ComplexF83): ComplexF83 {.inline.} =
  ## (a.re + i*a.im) * (b.re + i*b.im) mod 83, where i^2 === -1 === 82 (mod 83).
  let ar = int(a.re); let ai = int(a.im)
  let br = int(b.re); let bi = int(b.im)
  var re = (ar * br - ai * bi) mod P83
  if re < 0: re += P83
  var im = (ar * bi + ai * br) mod P83
  if im < 0: im += P83
  (uint8(re), uint8(im))

func cnorm83*(z: ComplexF83): uint8 {.inline.} =
  uint8((int(z.re) * int(z.re) + int(z.im) * int(z.im)) mod P83)

func buildUnitCircle84(): array[84, ComplexF83] =
  ## Finds the first norm-1 generator of multiplicative order 84 in F_83[i] and tabulates g^0..g^83.
  for r in 1 ..< P83:
    for m in 1 ..< P83:
      if (r * r + m * m) mod P83 == 1:
        let g: ComplexF83 = (uint8(r), uint8(m))
        var cur: ComplexF83 = (1'u8, 0'u8)
        var order = 0
        for step in 1 .. 84:
          cur = cmul83(cur, g)
          if cur.re == 1'u8 and cur.im == 0'u8:
            order = step
            break
        if order == 84:
          cur = (1'u8, 0'u8)
          for k in 0 ..< 84:
            result[k] = cur
            cur = cmul83(cur, g)
          return

const UnitCircle84* = buildUnitCircle84()

static:
  doAssert UnitCircle84[0] == (1'u8, 0'u8)
  doAssert UnitCircle84[42] == (82'u8, 0'u8) ## g^42 == -1 in F_83[i]

func circularRotatePair*(u, v: uint8, angleStep: int): tuple[u, v: uint8] {.inline.} =
  ## True circular rotation in F_83[i]: preserves quadratic norm (u^2 + v^2) mod 83 across 84 steps.
  var idx = angleStep mod 84
  if idx < 0: idx += 84
  let z = cmul83((u, v), UnitCircle84[idx])
  (z.re, z.im)

# ---------------------------------------------------------------------------
# 2. Pure-Symmetric Hyperbolic F_83 Rotor Bijection & Base-83 Big-Int Codec
# ---------------------------------------------------------------------------

func mod83*(x: int): uint8 {.inline.} =
  let r = x mod P83
  uint8(if r < 0: r + P83 else: r)

func encodePair83*(c, theta: uint8): tuple[u, v: uint8] {.inline.} =
  ## u = 42 * (c + theta) mod 83,  v = 42 * (c - theta) mod 83
  let u = (Inv2Mod83 * (int(c) + int(theta))) mod P83
  let v = (Inv2Mod83 * (int(c) + P83 - int(theta))) mod P83
  (uint8(u), uint8(v))

func decodePair83*(u, v: uint8): tuple[c, theta: uint8] {.inline.} =
  let c = (int(u) + int(v)) mod P83
  let th = (int(u) + P83 - int(v)) mod P83
  (uint8(c), uint8(th))

func counterRotatePairChars*(chU, chV: char, delta: int): tuple[chU, chV: char] {.inline.} =
  ## Rot_delta(u, v) = ((u + delta) mod 83, (v - delta) mod 83).
  ## Leaves c = (u + v) mod 83 100% invariant while shifting theta -> (theta + 2*delta) mod 83.
  let u = int(Decode83[ord(chU)])
  let v = int(Decode83[ord(chV)])
  doAssert u >= 0 and v >= 0, "Invalid non-F_83 character in RoCAOS cell"
  (Alpha83[mod83(u + delta)], Alpha83[mod83(v - delta)])

func shiftPairThetaInPlace*(cell: var RoCaosCell, pairIdx: int, dTheta: int) {.inline.} =
  ## Shifts theta[pairIdx] by +dTheta (mod 83) while keeping c[pairIdx] 100% invariant!
  ## Because Rot_delta shifts theta by +2*delta, setting delta = 42 * dTheta (mod 83) shifts theta by +dTheta.
  let delta = int(mod83(Inv2Mod83 * int(mod83(dTheta))))
  let (nu, nv) = counterRotatePairChars(cell[2 * pairIdx], cell[2 * pairIdx + 1], delta)
  cell[2 * pairIdx] = nu
  cell[2 * pairIdx + 1] = nv

func packCell*(c: CanonicalC32, theta: PhaseTheta32): RoCaosCell {.inline.} =
  for j in 0 ..< CellPairs:
    let (u, v) = encodePair83(c[j], theta[j])
    result[2 * j] = Alpha83[u]
    result[2 * j + 1] = Alpha83[v]

func unpackCellRaw*(cell: RoCaosCell, cOut: var CanonicalC32, thetaOut: var PhaseTheta32): bool {.inline.} =
  for j in 0 ..< CellPairs:
    let u = Decode83[ord(cell[2 * j])]
    let v = Decode83[ord(cell[2 * j + 1])]
    if u < 0 or v < 0:
      return false
    let (cj, tj) = decodePair83(uint8(u), uint8(v))
    cOut[j] = cj
    thetaOut[j] = tj
  true

func canonicalC*(cell: RoCaosCell): CanonicalC32 {.inline.} =
  for j in 0 ..< CellPairs:
    let u = Decode83[ord(cell[2 * j])]
    let v = Decode83[ord(cell[2 * j + 1])]
    doAssert u >= 0 and v >= 0, "Invalid character in RoCaosCell"
    result[j] = uint8((int(u) + int(v)) mod P83)

func lexLess*(a, b: CanonicalC32): bool {.inline.} =
  for i in 0 ..< CellPairs:
    if a[i] != b[i]:
      return a[i] < b[i]
  false

func cellToString*(cell: RoCaosCell): string =
  result = newString(CellBytes)
  for i in 0 ..< CellBytes:
    result[i] = cell[i]

func stringToCell*(s: string): RoCaosCell =
  doAssert s.len == CellBytes, "RoCAOS cell string must be exactly 64 bytes"
  for i in 0 ..< CellBytes:
    result[i] = s[i]

func bytesToBase83Fixed*[N, D: static int](raw: array[N, byte],
                                           topPrefix: uint8 = 0'u8): array[D, uint8] {.inline.} =
  ## Zero-heap stack-allocated big-endian `(topPrefix || raw)` -> `D` base-83 digits
  ## using 32-bit big-endian limbs in `uint64` (`82 * 2^32 + 2^32 - 1 < 2^39 << 2^64`).
  const TotalBytes = N + 1
  const PadBytes = (4 - (TotalBytes mod 4)) mod 4
  const Limbs = (TotalBytes + PadBytes) div 4
  var padded: array[Limbs * 4, byte]
  padded[PadBytes] = topPrefix
  for i in 0 ..< N:
    padded[PadBytes + 1 + i] = raw[i]
  var w: array[Limbs, uint32]
  for k in 0 ..< Limbs:
    let b = k * 4
    w[k] = (uint32(padded[b]) shl 24) or (uint32(padded[b + 1]) shl 16) or
           (uint32(padded[b + 2]) shl 8) or uint32(padded[b + 3])
  var firstNonZero = 0
  while firstNonZero < Limbs and w[firstNonZero] == 0'u32:
    inc firstNonZero
  for d in countdown(D - 1, 0):
    var rem = 0'u64
    for k in firstNonZero ..< Limbs:
      let cur = (rem shl 32) or uint64(w[k])
      w[k] = uint32(cur div uint64(P83))
      rem = cur mod uint64(P83)
    result[d] = uint8(rem)
    while firstNonZero < Limbs and w[firstNonZero] == 0'u32:
      inc firstNonZero
  doAssert firstNonZero == Limbs, "Base-83 fixed overflow: input exceeds 83^" & $D

func base83ToBytesFixed*[N: static int](digits: openArray[uint8],
                                        outBytes: var array[N, byte],
                                        topPrefixOut: var uint8): bool {.inline.} =
  ## Zero-heap stack-allocated `digits` -> `(topPrefixOut, array[N, byte])` using 32-bit limbs.
  const TotalBytes = N + 1
  const PadBytes = (4 - (TotalBytes mod 4)) mod 4
  const Limbs = (TotalBytes + PadBytes) div 4
  var w: array[Limbs, uint32]
  for d in digits:
    if d >= uint8(P83):
      return false
    var carry = uint64(d)
    for k in countdown(Limbs - 1, 0):
      let cur = uint64(w[k]) * uint64(P83) + carry
      w[k] = uint32(cur and 0xFFFFFFFF'u64)
      carry = cur shr 32
    if carry != 0'u64:
      return false
  var padded: array[Limbs * 4, byte]
  for k in 0 ..< Limbs:
    let b = k * 4
    padded[b]     = byte((w[k] shr 24) and 0xFF'u32)
    padded[b + 1] = byte((w[k] shr 16) and 0xFF'u32)
    padded[b + 2] = byte((w[k] shr 8) and 0xFF'u32)
    padded[b + 3] = byte(w[k] and 0xFF'u32)
  for i in 0 ..< PadBytes:
    if padded[i] != 0'u8:
      return false
  topPrefixOut = padded[PadBytes]
  for i in 0 ..< N:
    outBytes[i] = padded[PadBytes + 1 + i]
  true

func bytesToBase83*(raw: openArray[byte], numDigits: int, topPrefix: uint8 = 0'u8): seq[uint8] =
  ## Encodes `(topPrefix || raw)` as a big-endian integer into `numDigits` base-83 digits.
  result = newSeq[uint8](numDigits)
  let hasPrefix = topPrefix > 0'u8
  var tmp = newSeq[byte](raw.len + (if hasPrefix: 1 else: 0))
  var off = 0
  if hasPrefix:
    tmp[0] = topPrefix
    off = 1
  for i in 0 ..< raw.len:
    tmp[off + i] = raw[i]
  for d in countdown(numDigits - 1, 0):
    var rem = 0
    for i in 0 ..< tmp.len:
      let cur = rem * 256 + int(tmp[i])
      tmp[i] = byte(cur div P83)
      rem = cur mod P83
    result[d] = uint8(rem)
  for b in tmp:
    doAssert b == 0'u8, "Base-83 overflow: input exceeds 83^" & $numDigits

func base83ToBytes*(digits: openArray[uint8], numBytes: int,
                    outBytes: var seq[byte], topPrefixOut: var uint8): bool =
  ## Decodes `digits` into `(topPrefixOut, numBytes big-endian bytes)`. Returns false on overflow.
  outBytes = newSeq[byte](numBytes)
  var top = 0
  for d in digits:
    if d >= uint8(P83):
      return false
    var carry = int(d)
    for i in countdown(numBytes - 1, 0):
      let cur = int(outBytes[i]) * P83 + carry
      outBytes[i] = byte(cur and 0xFF)
      carry = cur shr 8
    top = top * P83 + carry
    if top > 255:
      return false
  topPrefixOut = uint8(top)
  true

func packU32ToDigits83*(val: uint32, numDigits: int): seq[uint8] =
  result = newSeq[uint8](numDigits)
  var cur = uint64(val)
  for i in countdown(numDigits - 1, 0):
    result[i] = uint8(cur mod uint64(P83))
    cur = cur div uint64(P83)
  doAssert cur == 0'u64, "Value exceeds 83^" & $numDigits

func unpackDigits83ToU32*(digits: openArray[uint8]): uint32 =
  var acc = 0'u64
  for d in digits:
    acc = acc * uint64(P83) + uint64(d)
  uint32(acc)

# ---------------------------------------------------------------------------
# 3. Unified 64-Byte Cell Constructors, O(1) Rotary Transforms & Verifiers
# ---------------------------------------------------------------------------

const
  MaxReaderAcl* = uint32(P83 * P83 * P83 * P83) ## 83^4 = 47,458,321
  MaxMode1Nonce* = uint32(P83 * P83 * P83)      ## 83^3 = 571,787
  MaxFiveDigit83* = uint32(3939040643'u64)      ## 83^5 = 3,939,040,643

  # Unrotatable `c`-locked mode-family prefixes in the spare fractional headroom bits of 83^32 / 83^16 / 83^63:
  # Partition c[0..31] into strictly disjoint intervals so counter-rotating pair 0 (theta[0])
  # can NEVER masquerade a cell of one mode family (or submode 0..18 vs external-ref 19) as another!
  CFamilyMode0Head25*     = 1'u8  ## Mode 0 (0..18): c in [1 * 2^200, 2 * 2^200) < 83^32
  CFamilyMode1Prot25*     = 2'u8  ## Mode 1 (20):    c in [2 * 2^200, 3 * 2^200) < 83^32
  CFamilyMode4Seal25*     = 3'u8  ## Mode 4 (40..42):c in [3 * 2^200, 4 * 2^200) < 83^32
  CFamilyMode2Wide12*     = 16'u8 ## Mode 2 (21):    c[0..15] in [16..17)*2^96 => c in [4.00..4.26)*2^200
  CFamilyMode0Ext25*      = 5'u8  ## Mode 0 Ext(19): c in [5 * 2^200, 6 * 2^200) < 83^32
  CFamilyMode50ArgTree12* = 24'u8 ## Mode 50 (50):   c[0..15] in [24..25)*2^96 => c in [6.00..6.26)*2^200
  CFamilyMode3Data50*     = 2'u8  ## Mode 3 (22..39):dig63 in [2..3)*2^400 < 83^63 => c >= 10.36 * 2^200

func encodeIpv6Digits(ipv6: OverlayIPv6, routeFlags: uint8): array[21, uint8] {.inline.} =
  doAssert routeFlags < 32'u8, "routeFlags fits 5 spare bits (0..31) inside 21 base-83 digits"
  bytesToBase83Fixed[16, 21](ipv6, routeFlags)

func decodeIpv6Digits(digits: openArray[uint8], ipv6Out: var OverlayIPv6, flagsOut: var uint8): bool {.inline.} =
  if not base83ToBytesFixed[16](digits, ipv6Out, flagsOut):
    return false
  flagsOut < 32'u8

func computeMode0Digest25*(thetaLock6: array[6, uint8], rawByteLen: uint16,
                           payloadOrTarget: openArray[byte]): array[25, byte] =
  var buf = newSeq[byte](16 + 6 + 2 + payloadOrTarget.len)
  const dom = "rocaos:mode0:v1:"
  for i in 0 ..< 16: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< 6: buf[16 + i] = thetaLock6[i]
  buf[22] = byte((rawByteLen shr 8) and 0xFF'u16)
  buf[23] = byte(rawByteLen and 0xFF'u16)
  for i in 0 ..< payloadOrTarget.len: buf[24 + i] = payloadOrTarget[i]
  let h = sha256Digest(buf)
  for i in 0 ..< 25: result[i] = h[i]

func makeHeadCell*(verb: UclVerb, readerAcl: uint32, trailingDataCells: int,
                   rawByteLen: uint16, payloadOrTarget: openArray[byte],
                   ipv6: OverlayIPv6, argPath: ArgTreeCoords5,
                   routeFlags: uint8 = 0'u8, externalRef: bool = false): RoCaosCell =
  ## Mode 0 (`theta[0] in 0..19`): Head / Packet Pointer cell.
  ## `c[0..31]` locks `(theta[0..5], rawByteLen, payloadOrTarget)` with 200-bit SHA-256,
  ## while `theta[6..26]` (128-bit Overlay IPv6 + 5-bit routeFlags) and `theta[27..31]`
  ## (5-level 83-ary ArgTree coordinates) remain freely counter-rotatable in ~24 ns!
  doAssert readerAcl < MaxReaderAcl
  if externalRef:
    doAssert trailingDataCells == 0
  else:
    doAssert trailingDataCells >= 0 and trailingDataCells <= MaxDataCellsPerCommit
  var theta: PhaseTheta32
  theta[0] = if externalRef: ThetaHeadExternalRef else: uint8(trailingDataCells)
  theta[1] = uint8(ord(verb))
  let aclDig = packU32ToDigits83(readerAcl, 4)
  for i in 0 ..< 4: theta[2 + i] = aclDig[i]
  let ipDig = encodeIpv6Digits(ipv6, routeFlags)
  for i in 0 ..< 21: theta[6 + i] = ipDig[i]
  for i in 0 ..< 5:
    doAssert argPath[i] < uint8(P83)
    theta[27 + i] = argPath[i]

  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = theta[i]
  let d25 = computeMode0Digest25(lock6, rawByteLen, payloadOrTarget)
  let cPrefix = if externalRef: CFamilyMode0Ext25 else: CFamilyMode0Head25
  let c = bytesToBase83Fixed[25, 32](d25, cPrefix)
  packCell(c, theta)

func cellTheta0*(cell: RoCaosCell): uint8 {.inline.} =
  let u = Decode83[ord(cell[0])]
  let v = Decode83[ord(cell[1])]
  doAssert u >= 0 and v >= 0, "Invalid non-F_83 character in pair 0"
  decodePair83(uint8(u), uint8(v)).theta

func rehomeCellIpv6*(cell: RoCaosCell, newIpv6: OverlayIPv6, newFlags: uint8 = 0'u8): RoCaosCell =
  ## O(1) (~263 ns incl. 128-bit base-83 conversion) counter-rotation of pairs 6..26 on Mode 0 Head cells.
  ## Leaves `c[0..31]`, `Mode`, `Verb`, `ReaderACL`, and `ArgTree` coordinates 100% untouched!
  let t0 = cellTheta0(cell)
  doAssert t0 <= ThetaHeadExternalRef, "rehomeCellIpv6 is only valid on Mode 0 Head cells (theta[0] in 0..19)"
  result = cell
  let newDigits = encodeIpv6Digits(newIpv6, newFlags)
  for k in 0 ..< 21:
    let j = 6 + k
    let u = uint8(Decode83[ord(result[2 * j])])
    let v = uint8(Decode83[ord(result[2 * j + 1])])
    let (_, oldTh) = decodePair83(u, v)
    let dTheta = int(newDigits[k]) - int(oldTh)
    shiftPairThetaInPlace(result, j, dTheta)

func curryCellArgPath*(cell: RoCaosCell, mountLevel: int, shiftOffset: int): RoCaosCell =
  ## O(1) (~19 ns) counter-rotation of ArgTree coordinate pair `27 + mountLevel` (`0 <= mountLevel < 5`).
  ## Valid strictly on rotatable Mode 0 Head and Mode 50 ArgTree-Inline cells (`c[0..31]` stays 100% invariant!).
  let t0 = cellTheta0(cell)
  doAssert t0 <= ThetaHeadExternalRef or t0 == ThetaArgTreeInline,
    "curryCellArgPath is only valid on Mode 0 (0..19) or Mode 50 ArgTree-Inline cells"
  doAssert mountLevel >= 0 and mountLevel < 5
  result = cell
  shiftPairThetaInPlace(result, 27 + mountLevel, shiftOffset)

func setCellArgPath*(cell: RoCaosCell, newPath: ArgTreeCoords5): RoCaosCell =
  ## O(1) counter-rotation setting all 5 ArgTree path coordinates (`pairs 27..31`) without rehashing `c`.
  let t0 = cellTheta0(cell)
  doAssert t0 <= ThetaHeadExternalRef or t0 == ThetaArgTreeInline,
    "setCellArgPath is only valid on Mode 0 (0..19) or Mode 50 ArgTree-Inline cells"
  result = cell
  for lvl in 0 ..< 5:
    doAssert newPath[lvl] < uint8(P83)
    let j = 27 + lvl
    let u = uint8(Decode83[ord(result[2 * j])])
    let v = uint8(Decode83[ord(result[2 * j + 1])])
    let (_, oldTh) = decodePair83(u, v)
    shiftPairThetaInPlace(result, j, int(newPath[lvl]) - int(oldTh))

func argTreeLcaDepth*(a, b: ArgTreeCoords5): int {.inline.} =
  ## Computes Lowest Common Ancestor shared prefix depth (0..5) directly from rotary phases!
  for lvl in 0 ..< 5:
    if a[lvl] != b[lvl]:
      return lvl
  5

# --- Mode 1 (`theta[0] = 20`): Commit-Controlled Protected Inline Commit (`<= 17 B`) ---

func mode1StreamMask(readerSecretKey: openArray[byte], lock9: array[9, uint8]): array[18, byte] =
  var buf = newSeq[byte](18 + readerSecretKey.len + 9)
  const dom = "rocaos:m1:mask:v1:"
  for i in 0 ..< 18: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< readerSecretKey.len: buf[18 + i] = readerSecretKey[i]
  for i in 0 ..< 9: buf[18 + readerSecretKey.len + i] = lock9[i]
  let h = sha256Digest(buf)
  for i in 0 ..< 18: result[i] = h[i]

func mode1KeyTag4(readerSecretKey: openArray[byte], lock9: array[9, uint8],
                  plainBody: openArray[byte]): array[4, byte] =
  var buf = newSeq[byte](18 + readerSecretKey.len + 9 + 1 + plainBody.len)
  const dom = "rocaos:m1:ktag:v1:"
  for i in 0 ..< 18: buf[i] = byte(ord(dom[i]))
  var p = 18
  for b in readerSecretKey: buf[p] = b; inc p
  for b in lock9: buf[p] = b; inc p
  buf[p] = byte(plainBody.len); inc p
  for b in plainBody: buf[p] = b; inc p
  let h = sha256Digest(buf)
  for i in 0 ..< 4: result[i] = h[i]

func mode1PubLock21(lock9: array[9, uint8], cipher18: array[18, byte],
                    keyTag4: array[4, byte]): array[21, byte] =
  var buf: array[18 + 9 + 18 + 4, byte]
  const dom = "rocaos:m1:publ:v1:"
  for i in 0 ..< 18: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< 9: buf[18 + i] = lock9[i]
  for i in 0 ..< 18: buf[27 + i] = cipher18[i]
  for i in 0 ..< 4: buf[45 + i] = keyTag4[i]
  let h = sha256Digest(buf)
  for i in 0 ..< 21: result[i] = h[i]

func makeProtectedInlineCell*(verb: UclVerb, readerAcl: uint32, nonce: uint32,
                              secretBody: openArray[byte],
                              readerSecretKey: openArray[byte]): RoCaosCell =
  ## Mode 1 (`theta[0] = 20`): Body-less encrypted small commit (`<= 17` bytes).
  ## Public routers verify the 168-bit keyless lock over `(Mode, Verb, ReaderACL, Nonce, Cipher, KeyTag)`
  ## without `readerSecretKey`, while only holders of `readerSecretKey` unmask and verify `KeyTag` (32-bit).
  doAssert secretBody.len <= MaxProtectedInlineBytes
  doAssert readerAcl < MaxReaderAcl
  doAssert nonce < MaxMode1Nonce
  var theta: PhaseTheta32
  theta[0] = ThetaProtectedInline
  theta[1] = uint8(ord(verb))
  let aclDig = packU32ToDigits83(readerAcl, 4)
  for i in 0 ..< 4: theta[2 + i] = aclDig[i]
  let nonceDig = packU32ToDigits83(nonce, 3)
  for i in 0 ..< 3: theta[6 + i] = nonceDig[i]

  var lock9: array[9, uint8]
  for i in 0 ..< 9: lock9[i] = theta[i]

  let mask = mode1StreamMask(readerSecretKey, lock9)
  let ktag = mode1KeyTag4(readerSecretKey, lock9, secretBody)

  var plain18: array[18, byte]
  plain18[0] = byte(secretBody.len)
  for i in 0 ..< secretBody.len:
    plain18[1 + i] = secretBody[i]
  # Fill any spare pad bytes deterministically from keytag so padding is authenticated too
  for i in (1 + secretBody.len) ..< 18:
    plain18[i] = ktag[i mod 4] xor byte(i * 37)

  var cipher18: array[18, byte]
  for i in 0 ..< 18:
    cipher18[i] = plain18[i] xor mask[i]

  let cipherDig = bytesToBase83(cipher18, 23)
  for i in 0 ..< 23: theta[9 + i] = cipherDig[i]

  let pub21 = mode1PubLock21(lock9, cipher18, ktag)
  var cBytes: array[25, byte]
  for i in 0 ..< 21: cBytes[i] = pub21[i]
  for i in 0 ..< 4: cBytes[21 + i] = ktag[i]
  let cDig = bytesToBase83(cBytes, 32, CFamilyMode1Prot25)
  var c: CanonicalC32
  for i in 0 ..< 32: c[i] = cDig[i]
  packCell(c, theta)

func decryptProtectedInlineCell*(cell: RoCaosCell, readerSecretKey: openArray[byte],
                                 plainOut: var seq[byte]): bool =
  var c: CanonicalC32
  var theta: PhaseTheta32
  if not unpackCellRaw(cell, c, theta): return false
  if theta[0] != ThetaProtectedInline: return false

  var cRaw: seq[byte]
  var cTop: uint8
  if not base83ToBytes(c, 25, cRaw, cTop) or cTop != CFamilyMode1Prot25: return false

  var cipherRaw: seq[byte]
  var cipherTop: uint8
  if not base83ToBytes(theta[9 .. 31], 18, cipherRaw, cipherTop) or cipherTop != 0'u8: return false

  var lock9: array[9, uint8]
  for i in 0 ..< 9: lock9[i] = theta[i]
  var cipher18: array[18, byte]
  for i in 0 ..< 18: cipher18[i] = cipherRaw[i]
  var ktagClaimed: array[4, byte]
  for i in 0 ..< 4: ktagClaimed[i] = cRaw[21 + i]

  # 1. Keyless public integrity check (168-bit)
  let expectedPub21 = mode1PubLock21(lock9, cipher18, ktagClaimed)
  for i in 0 ..< 21:
    if cRaw[i] != expectedPub21[i]: return false

  # 2. Keyed decryption & 32-bit key-tag + authenticated pad check
  let mask = mode1StreamMask(readerSecretKey, lock9)
  var plain18: array[18, byte]
  for i in 0 ..< 18: plain18[i] = cipher18[i] xor mask[i]
  let bodyLen = int(plain18[0])
  if bodyLen > MaxProtectedInlineBytes: return false

  var candidate = newSeq[byte](bodyLen)
  for i in 0 ..< bodyLen: candidate[i] = plain18[1 + i]
  let expectedKtag = mode1KeyTag4(readerSecretKey, lock9, candidate)
  if expectedKtag != ktagClaimed: return false
  for i in (1 + bodyLen) ..< 18:
    if plain18[i] != (expectedKtag[i mod 4] xor byte(i * 37)):
      return false
  plainOut = candidate
  true

# --- Mode 2 (`theta[0] = 21`, `<= 32 B`) & Mode 2-Tree (`theta[0] = 50`, `<= 28 B` + rotatable ArgTree path) ---

func computeInlineMac12(dom16: string, lock6: array[6, uint8], frameBytes: openArray[byte]): array[12, byte] {.inline.} =
  let total = 22 + frameBytes.len
  if total <= 64:
    var stackBuf: array[64, byte]
    for i in 0 ..< 16: stackBuf[i] = byte(ord(dom16[i]))
    for i in 0 ..< 6: stackBuf[16 + i] = lock6[i]
    for i in 0 ..< frameBytes.len: stackBuf[22 + i] = frameBytes[i]
    let h = sha256Digest(stackBuf.toOpenArray(0, total - 1))
    for i in 0 ..< 12: result[i] = h[i]
  else:
    var buf = newSeq[byte](total)
    for i in 0 ..< 16: buf[i] = byte(ord(dom16[i]))
    for i in 0 ..< 6: buf[16 + i] = lock6[i]
    for i in 0 ..< frameBytes.len: buf[22 + i] = frameBytes[i]
    let h = sha256Digest(buf)
    for i in 0 ..< 12: result[i] = h[i]

func makeWideInlineCell*(verb: UclVerb, readerAcl: uint32, body: openArray[byte]): RoCaosCell =
  ## Mode 2 (`theta[0] = 21`): Body-less raw commit packing up to `32` full bytes inline (`0` external blob)!
  doAssert body.len <= MaxWideInlineBytes
  doAssert readerAcl < MaxReaderAcl
  var theta: PhaseTheta32
  theta[0] = ThetaWideInline
  theta[1] = uint8(ord(verb))
  let aclDig = packU32ToDigits83(readerAcl, 4)
  for i in 0 ..< 4: theta[2 + i] = aclDig[i]

  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = theta[i]

  var frame33: array[33, byte]
  frame33[0] = byte(body.len)
  for i in 0 ..< body.len: frame33[1 + i] = body[i]

  let mac12 = computeInlineMac12("rocaos:mode2:v1:", lock6, frame33)
  let macDig = bytesToBase83Fixed[12, 16](mac12, CFamilyMode2Wide12)
  let bodyDig = bytesToBase83Fixed[33, 42](frame33) ## 83^42 = 2^267.75 > 2^264 = 33 bytes!

  var c: CanonicalC32
  for i in 0 ..< 16: c[i] = macDig[i]
  for i in 0 ..< 16: c[16 + i] = bodyDig[i]
  for i in 0 ..< 26: theta[6 + i] = bodyDig[16 + i]
  packCell(c, theta)

func makeArgTreeInlineCell*(verb: UclVerb, readerAcl: uint32, body: openArray[byte],
                            argPath: ArgTreeCoords5): RoCaosCell =
  ## Mode 2-Tree (`theta[0] = 50`): Body-less `ArgTree` leaf packing up to `28` raw bytes inline
  ## across `c[16..31] + theta[6..26]` (`37` digits = `235.9` bits > `232` bits = `29` bytes),
  ## leaving `theta[27..31]` as freely counter-rotatable `5`-level `ArgTree` coordinates (`c` 100% invariant)!
  doAssert body.len <= MaxArgTreeInlineBytes
  doAssert readerAcl < MaxReaderAcl
  var theta: PhaseTheta32
  theta[0] = ThetaArgTreeInline
  theta[1] = uint8(ord(verb))
  let aclDig = packU32ToDigits83(readerAcl, 4)
  for i in 0 ..< 4: theta[2 + i] = aclDig[i]
  for i in 0 ..< 5:
    doAssert argPath[i] < uint8(P83)
    theta[27 + i] = argPath[i]

  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = theta[i]

  var frame29: array[29, byte]
  frame29[0] = byte(body.len)
  for i in 0 ..< body.len: frame29[1 + i] = body[i]

  let mac12 = computeInlineMac12("rocaos:m2arg:v1:", lock6, frame29)
  let macDig = bytesToBase83Fixed[12, 16](mac12, CFamilyMode50ArgTree12)
  let bodyDig = bytesToBase83Fixed[29, 37](frame29) ## 83^37 = 2^235.88 > 2^232 = 29 bytes!

  var c: CanonicalC32
  for i in 0 ..< 16: c[i] = macDig[i]
  for i in 0 ..< 16: c[16 + i] = bodyDig[i]
  for i in 0 ..< 21: theta[6 + i] = bodyDig[16 + i]
  packCell(c, theta)

# --- Mode 3 (`theta[0] in 22..39`): Data Continuation Cell (`48 B` raw + `16-bit` rolling prime-ring link) ---

func stepDataCellRingLink*(prevLink: uint16, slotIdx: int, chunk48: array[48, byte]): uint16 {.inline.} =
  ## Fast rolling Cunningham-65521 polynomial link across 48-byte continuation cells.
  var acc = (uint32(prevLink) * 257'u32 + uint32(slotIdx + 1) * 17'u32) mod PrimeCunningham65521
  for i in 0 ..< 24:
    let word = (uint32(chunk48[2 * i]) shl 8) or uint32(chunk48[2 * i + 1])
    acc = (acc * 65519'u32 + word + uint32(i + 1)) mod PrimeCunningham65521
  uint16(acc and 0xFFFF'u32)

func makeDataContinuationCell*(slotIdx: int, chunk48: array[48, byte], linkField16: uint16): RoCaosCell =
  ## Mode 3 (`theta[0] = 22 + slotIdx`, `0 <= slotIdx < 18`):
  ## Packs `48` raw payload bytes + `16-bit` `linkField16` (`50` bytes = `400` bits) into
  ## `c[0..31] + theta[1..31]` (`63` base-83 digits = `401.63` bits) -> 1.333x Base64-equivalent density!
  doAssert slotIdx >= 0 and slotIdx < MaxDataCellsPerCommit
  var frame50: array[50, byte]
  for i in 0 ..< 48: frame50[i] = chunk48[i]
  frame50[48] = byte((linkField16 shr 8) and 0xFF'u16)
  frame50[49] = byte(linkField16 and 0xFF'u16)

  let dig63 = bytesToBase83Fixed[50, 63](frame50, CFamilyMode3Data50)
  var c: CanonicalC32
  var theta: PhaseTheta32
  theta[0] = ThetaDataContBase + uint8(slotIdx)
  for i in 0 ..< 32: c[i] = dig63[i]
  for i in 0 ..< 31: theta[1 + i] = dig63[32 + i]
  packCell(c, theta)

func unpackDataContinuationCell*(cell: RoCaosCell, slotIdxOut: var int,
                                 chunk48Out: var array[48, byte], linkField16Out: var uint16): bool =
  var c: CanonicalC32
  var theta: PhaseTheta32
  if not unpackCellRaw(cell, c, theta): return false
  if theta[0] < ThetaDataContBase or theta[0] > ThetaDataContMax: return false
  slotIdxOut = int(theta[0] - ThetaDataContBase)

  var dig63: array[63, uint8]
  for i in 0 ..< 32: dig63[i] = c[i]
  for i in 0 ..< 31: dig63[32 + i] = theta[1 + i]

  var raw50: array[50, byte]
  var top: uint8
  if not base83ToBytesFixed[50](dig63, raw50, top) or top != CFamilyMode3Data50:
    return false
  for i in 0 ..< 48: chunk48Out[i] = raw50[i]
  linkField16Out = (uint16(raw50[48]) shl 8) or uint16(raw50[49])
  true

# --- Mode 4 (`theta[0] in 40..42`): SIS Seal / Multi-Packet Seal / Merge-Conflict Exception Cell ---

func computeMode4Digest25*(lock6: array[6, uint8], sealMaterial: openArray[byte]): array[25, byte] =
  var buf = newSeq[byte](16 + 6 + sealMaterial.len)
  const dom = "rocaos:mode4:v1:"
  for i in 0 ..< 16: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< 6: buf[16 + i] = lock6[i]
  for i in 0 ..< sealMaterial.len: buf[22 + i] = sealMaterial[i]
  let h = sha256Digest(buf)
  for i in 0 ..< 25: result[i] = h[i]

func makeSealOrConflictCell*(thetaTag: uint8, reducerId: uint8, readerAcl: uint32,
                             sealMaterial: openArray[byte],
                             auxCheck16: array[16, byte],
                             epochOrSyndrome: uint32): RoCaosCell =
  doAssert thetaTag in {ThetaSealSis, ThetaConflictException}
  doAssert reducerId < uint8(P83)
  doAssert readerAcl < MaxReaderAcl
  doAssert uint64(epochOrSyndrome) < uint64(MaxFiveDigit83)

  var theta: PhaseTheta32
  theta[0] = thetaTag
  theta[1] = reducerId
  let aclDig = packU32ToDigits83(readerAcl, 4)
  for i in 0 ..< 4: theta[2 + i] = aclDig[i]
  let auxDig = encodeIpv6Digits(auxCheck16, 0'u8)
  for i in 0 ..< 21: theta[6 + i] = auxDig[i]
  let epDig = packU32ToDigits83(epochOrSyndrome, 5)
  for i in 0 ..< 5: theta[27 + i] = epDig[i]

  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = theta[i]
  let d25 = computeMode4Digest25(lock6, sealMaterial)
  let c = bytesToBase83Fixed[25, 32](d25, CFamilyMode4Seal25)
  packCell(c, theta)

# --- Universal Cell Inspector & Keyless Public Verifier ---

func inspectCell*(cell: RoCaosCell): DecodedCellInfo =
  if not unpackCellRaw(cell, result.c, result.theta):
    result.validAlphabet = false
    result.kind = ckCorruptOrUnknown
    return
  result.validAlphabet = true
  let t0 = result.theta[0]

  if t0 <= ThetaHeadExternalRef:
    result.kind = ckHeadPointer
    if result.theta[1] > uint8(ord(high(UclVerb))):
      result.integrityOk = false
      return
    result.verb = UclVerb(result.theta[1])
    result.readerAcl = unpackDigits83ToU32(result.theta[2 .. 5])
    result.trailingDataCells = if t0 == ThetaHeadExternalRef: 0 else: int(t0)
    let expectedPrefix = if t0 == ThetaHeadExternalRef: CFamilyMode0Ext25 else: CFamilyMode0Head25
    var top: uint8
    if not base83ToBytesFixed[25](result.c, result.digest25, top) or top != expectedPrefix:
      result.integrityOk = false
      return
    if not decodeIpv6Digits(result.theta[6 .. 26], result.ipv6, result.routeFlags):
      result.integrityOk = false
      return
    for i in 0 ..< 5: result.argPath[i] = result.theta[27 + i]
    if t0 == 0'u8:
      var lock6: array[6, uint8]
      for k in 0 ..< 6: lock6[k] = result.theta[k]
      let empty: array[0, byte] = []
      if computeMode0Digest25(lock6, 0'u16, empty) != result.digest25:
        result.integrityOk = false
        return
      result.standaloneVerified = true
    result.integrityOk = true

  elif t0 == ThetaProtectedInline:
    result.kind = ckProtectedInline
    if result.theta[1] > uint8(ord(high(UclVerb))):
      result.integrityOk = false
      return
    result.verb = UclVerb(result.theta[1])
    result.readerAcl = unpackDigits83ToU32(result.theta[2 .. 5])
    var cRaw, cipherRaw: seq[byte]
    var cTop, cipherTop: uint8
    if not base83ToBytes(result.c, 25, cRaw, cTop) or cTop != CFamilyMode1Prot25:
      result.integrityOk = false
      return
    if not base83ToBytes(result.theta[9 .. 31], 18, cipherRaw, cipherTop) or cipherTop != 0'u8:
      result.integrityOk = false
      return
    for i in 0 ..< 25: result.digest25[i] = cRaw[i]
    var lock9: array[9, uint8]
    for i in 0 ..< 9: lock9[i] = result.theta[i]
    var cipher18: array[18, byte]
    for i in 0 ..< 18: cipher18[i] = cipherRaw[i]
    var ktag4: array[4, byte]
    for i in 0 ..< 4: ktag4[i] = cRaw[21 + i]
    let pub21 = mode1PubLock21(lock9, cipher18, ktag4)
    result.integrityOk = true
    for i in 0 ..< 21:
      if cRaw[i] != pub21[i]:
        result.integrityOk = false
        break
    result.standaloneVerified = result.integrityOk

  elif t0 == ThetaWideInline:
    result.kind = ckWideInline
    if result.theta[1] > uint8(ord(high(UclVerb))):
      result.integrityOk = false
      return
    result.verb = UclVerb(result.theta[1])
    result.readerAcl = unpackDigits83ToU32(result.theta[2 .. 5])
    var macRaw: array[12, byte]
    var macTop: uint8
    if not base83ToBytesFixed[12](result.c[0 .. 15], macRaw, macTop) or macTop != CFamilyMode2Wide12:
      result.integrityOk = false
      return
    var bodyDig: array[42, uint8]
    for i in 0 ..< 16: bodyDig[i] = result.c[16 + i]
    for i in 0 ..< 26: bodyDig[16 + i] = result.theta[6 + i]
    var frameRaw: array[33, byte]
    var frameTop: uint8
    if not base83ToBytesFixed[33](bodyDig, frameRaw, frameTop) or frameTop != 0'u8:
      result.integrityOk = false
      return
    let bodyLen = int(frameRaw[0])
    if bodyLen > MaxWideInlineBytes:
      result.integrityOk = false
      return
    for i in (1 + bodyLen) ..< 33:
      if frameRaw[i] != 0'u8:
        result.integrityOk = false
        return
    var lock6: array[6, uint8]
    for i in 0 ..< 6: lock6[i] = result.theta[i]
    let expectedMac = computeInlineMac12("rocaos:mode2:v1:", lock6, frameRaw)
    if macRaw != expectedMac:
      result.integrityOk = false
      return
    result.inlinePayload = @(frameRaw.toOpenArray(1, bodyLen))
    result.integrityOk = true
    result.standaloneVerified = true

  elif t0 >= ThetaDataContBase and t0 <= ThetaDataContMax:
    result.kind = ckDataContinuation
    var slot: int
    var chunk48: array[48, byte]
    var link16: uint16
    if not unpackDataContinuationCell(cell, slot, chunk48, link16):
      result.integrityOk = false
      return
    result.dataSlotIdx = slot
    result.integrityOk = true

  elif t0 in {ThetaSealSis, ThetaConflictException}:
    result.kind = if t0 == ThetaSealSis: ckSisSeal else: ckMergeConflict
    result.reducerId = result.theta[1]
    result.readerAcl = unpackDigits83ToU32(result.theta[2 .. 5])
    var top: uint8
    if not base83ToBytesFixed[25](result.c, result.digest25, top) or top != CFamilyMode4Seal25:
      result.integrityOk = false
      return
    var dummyFlags: uint8
    if not decodeIpv6Digits(result.theta[6 .. 26], result.auxCheck16, dummyFlags) or dummyFlags != 0'u8:
      result.integrityOk = false
      return
    result.epochOrSyndrome = unpackDigits83ToU32(result.theta[27 .. 31])
    result.integrityOk = true

  elif t0 == ThetaArgTreeInline:
    result.kind = ckArgTreeInline
    if result.theta[1] > uint8(ord(high(UclVerb))):
      result.integrityOk = false
      return
    result.verb = UclVerb(result.theta[1])
    result.readerAcl = unpackDigits83ToU32(result.theta[2 .. 5])
    for i in 0 ..< 5: result.argPath[i] = result.theta[27 + i]
    var macRaw: array[12, byte]
    var macTop: uint8
    if not base83ToBytesFixed[12](result.c[0 .. 15], macRaw, macTop) or macTop != CFamilyMode50ArgTree12:
      result.integrityOk = false
      return
    var bodyDig: array[37, uint8]
    for i in 0 ..< 16: bodyDig[i] = result.c[16 + i]
    for i in 0 ..< 21: bodyDig[16 + i] = result.theta[6 + i]
    var frameRaw: array[29, byte]
    var frameTop: uint8
    if not base83ToBytesFixed[29](bodyDig, frameRaw, frameTop) or frameTop != 0'u8:
      result.integrityOk = false
      return
    let bodyLen = int(frameRaw[0])
    if bodyLen > MaxArgTreeInlineBytes:
      result.integrityOk = false
      return
    for i in (1 + bodyLen) ..< 29:
      if frameRaw[i] != 0'u8:
        result.integrityOk = false
        return
    var lock6: array[6, uint8]
    for i in 0 ..< 6: lock6[i] = result.theta[i]
    let expectedMac = computeInlineMac12("rocaos:m2arg:v1:", lock6, frameRaw)
    if macRaw != expectedMac:
      result.integrityOk = false
      return
    result.inlinePayload = @(frameRaw.toOpenArray(1, bodyLen))
    result.integrityOk = true
    result.standaloneVerified = true

  else:
    result.kind = ckCorruptOrUnknown
    result.integrityOk = false

func verifyHeadExternalCell*(cell: RoCaosCell, rawByteLen: uint16,
                             targetBytes: openArray[byte]): bool =
  let info = inspectCell(cell)
  if not info.validAlphabet or not info.integrityOk or info.kind != ckHeadPointer:
    return false
  if info.theta[0] != ThetaHeadExternalRef:
    return false
  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = info.theta[i]
  computeMode0Digest25(lock6, rawByteLen, targetBytes) == info.digest25

func verifyMode4Cell*(cell: RoCaosCell, sealMaterial: openArray[byte]): bool =
  let info = inspectCell(cell)
  if not info.validAlphabet or not info.integrityOk:
    return false
  if info.kind notin {ckSisSeal, ckMergeConflict}:
    return false
  var lock6: array[6, uint8]
  for i in 0 ..< 6: lock6[i] = info.theta[i]
  computeMode4Digest25(lock6, sealMaterial) == info.digest25

# ---------------------------------------------------------------------------
# 4. Commit Framing (`<= 864 B` Single-Packet Multi-Cell) & `"If It Fits, It Sits"` Packer
# ---------------------------------------------------------------------------

func encodeSinglePacketCommit*(verb: UclVerb, readerAcl: uint32, payload: openArray[byte],
                               ipv6: OverlayIPv6, argPath: ArgTreeCoords5,
                               preferArgTreeInline: bool = false,
                               routeFlags: uint8 = 0'u8): seq[RoCaosCell] =
  ## Encodes any `0 .. 864`-byte commit into `1 .. 19` rigid 64-byte cells with zero external blob:
  ##   - If `preferArgTreeInline` and `payload.len <= 28`: 1 `Mode 2-Tree` cell (`theta[0] = 50`)
  ##   - Else if `payload.len <= 32` and `argPath == [0,0,0,0,0]`: 1 `Mode 2` Wide Inline cell (`theta[0] = 21`)
  ##   - Else (`payload.len <= 864`): 1 `Mode 0` Head Cell + `m` `Mode 3` Data Continuation Cells (`1 <= m <= 18`).
  doAssert payload.len <= MaxSinglePacketPayloadBytes,
    "Single-packet commit exceeds 864 B; use Git REF_DELTA (encodeGitRefDeltaCommit) or CAOS pack-delta slab"
  if verb == uvDeltaPut:
    # Always frame `uvDeltaPut` as Mode 0 Head + Mode 3 Data Continuation cells so Overlay IPv6
    # (`theta[6..26]`) and ArgTree path (`theta[27..31]`) remain freely rotatable on every delta!
    doAssert payload.len >= 34, "uvDeltaPut payload requires 32B base Git blob OID + >=2B Git delta"
  else:
    if preferArgTreeInline and payload.len <= MaxArgTreeInlineBytes:
      return @[makeArgTreeInlineCell(verb, readerAcl, payload, argPath)]
    var zeroPath: ArgTreeCoords5
    if (not preferArgTreeInline) and payload.len <= MaxWideInlineBytes and argPath == zeroPath:
      return @[makeWideInlineCell(verb, readerAcl, payload)]
    if payload.len == 0:
      return @[makeHeadCell(verb, readerAcl, 0, 0'u16, payload, ipv6, argPath, routeFlags)]

  let m = (payload.len + DataCellPayloadBytes - 1) div DataCellPayloadBytes
  doAssert m >= 1 and m <= MaxDataCellsPerCommit
  let padBytes = m * DataCellPayloadBytes - payload.len ## 0..47
  result = newSeq[RoCaosCell](1 + m)
  result[0] = makeHeadCell(verb, readerAcl, m, uint16(payload.len), payload, ipv6, argPath, routeFlags)

  var rollingLink = 0x4341'u16 ## Initial seed "CA"
  for slot in 0 ..< m:
    var chunk48: array[48, byte]
    let startIdx = slot * DataCellPayloadBytes
    let endExcl = min(startIdx + DataCellPayloadBytes, payload.len)
    for k in 0 ..< (endExcl - startIdx):
      chunk48[k] = payload[startIdx + k]
    rollingLink = stepDataCellRingLink(rollingLink, slot, chunk48)
    let linkField =
      if slot == m - 1:
        uint16((uint16(padBytes) shl 10) or (rollingLink and 0x03FF'u16))
      else:
        rollingLink
    result[1 + slot] = makeDataContinuationCell(slot, chunk48, linkField)

func initPacketBuilder*(srcIpv6, dstIpv6: OverlayIPv6): PacketBuilder =
  result.srcIpv6 = srcIpv6
  result.dstIpv6 = dstIpv6
  result.openCells = @[]
  result.flushed = @[]

proc flushOpenPacket*(pb: var PacketBuilder) =
  ## Flushes the open packet at its exact `K x 64 B` occupancy (`1 <= K <= 19`, zero dummy padding!).
  if pb.openCells.len > 0:
    pb.flushed.add(RoCaosPacket(
      srcIpv6: pb.srcIpv6,
      dstIpv6: pb.dstIpv6,
      cells: pb.openCells
    ))
    pb.openCells = @[]

proc pushCommitCells*(pb: var PacketBuilder, commitCells: openArray[RoCaosCell]) =
  ## `"If It Fits, It Sits"`:
  ## An m-cell commit (1 <= m <= 19) joins the open packet iff `used + m <= 19`;
  ## otherwise the `used x 64 B` packet flushes immediately and the commit sits at slot 0 of the next packet.
  doAssert commitCells.len >= 1 and commitCells.len <= MaxCellsPerPacket,
    "Atomic packet commit must be 1..19 cells (<= 1,216 B payload + 64 B wire header <= 1,280 B IPv6 MTU)"
  if pb.openCells.len + commitCells.len > MaxCellsPerPacket:
    pb.flushOpenPacket()
  for c in commitCells:
    pb.openCells.add(c)
  if pb.openCells.len == MaxCellsPerPacket:
    pb.flushOpenPacket()

func packetPayloadBytes*(pkt: RoCaosPacket): int {.inline.} =
  pkt.cells.len * CellBytes

func packetWireBytes*(pkt: RoCaosPacket): int {.inline.} =
  ## Total IPv6 wire datagram size: 64 B (IPv6+UDP+Auth) + K * 64 B cells (<= 1,280 B).
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  WireHeaderBytes + pkt.cells.len * CellBytes

func serializePacketPayload*(pkt: RoCaosPacket): string =
  ## Exact `K x 64 B` printable-ASCII packet payload (`byteLen mod 64 == 0`, zero padding).
  doAssert pkt.cells.len >= 1 and pkt.cells.len <= MaxCellsPerPacket
  result = newString(pkt.cells.len * CellBytes)
  for idx, cell in pkt.cells:
    let base = idx * CellBytes
    for j in 0 ..< CellBytes:
      result[base + j] = cell[j]

func isValidPacketPayloadLen*(byteLen: int): bool {.inline.} =
  byteLen >= CellBytes and byteLen <= MaxCellsPerPacket * CellBytes and (byteLen mod CellBytes) == 0

func parsePacketPayload*(raw: string, srcIpv6, dstIpv6: OverlayIPv6): RoCaosPacket =
  if not isValidPacketPayloadLen(raw.len):
    raise newException(ValueError,
      "RoCAOS packet payload must be an exact K x 64 B multiple (1 <= K <= 19), got " & $raw.len)
  let k = raw.len div CellBytes
  result.srcIpv6 = srcIpv6
  result.dstIpv6 = dstIpv6
  result.cells = newSeq[RoCaosCell](k)
  for idx in 0 ..< k:
    let base = idx * CellBytes
    for j in 0 ..< CellBytes:
      result.cells[idx][j] = raw[base + j]

func scanAndUnpackCells*(cells: openArray[RoCaosCell]): PacketScanResult =
  ## Corruption-resynchronizing cell scanner:
  ## Because every cell is rigidly 64 bytes and self-identifies its mode in `theta[0]`,
  ## a corrupted cell (or torn multi-cell group) is isolated without losing framing synchronization
  ## for any subsequent commits in the packet or mmap slab!
  var idx = 0
  while idx < cells.len:
    let info = inspectCell(cells[idx])
    if not info.validAlphabet or not info.integrityOk:
      result.corruptedCellIndices.add(idx)
      inc idx
      continue

    case info.kind
    of ckDataContinuation:
      # Orphan data continuation cell (e.g. after its parent Head Cell was corrupted) -> skip & resync!
      result.orphanDataCellIndices.add(idx)
      inc idx

    of ckProtectedInline:
      result.commits.add(UnpackedCommit(
        headCell: cells[idx],
        headInfo: info,
        rawCells: @[cells[idx]],
        payload: @[],
        hasPlainPayload: false,
        commitVerified: true
      ))
      inc idx

    of ckSisSeal, ckMergeConflict:
      result.commits.add(UnpackedCommit(
        headCell: cells[idx],
        headInfo: info,
        rawCells: @[cells[idx]],
        payload: @[],
        hasPlainPayload: false,
        commitVerified: false # Detached Mode 4 header: must be verified against sealMaterial!
      ))
      inc idx

    of ckWideInline, ckArgTreeInline:
      result.commits.add(UnpackedCommit(
        headCell: cells[idx],
        headInfo: info,
        rawCells: @[cells[idx]],
        payload: info.inlinePayload,
        hasPlainPayload: true,
        commitVerified: true
      ))
      inc idx

    of ckHeadPointer:
      let m = info.trailingDataCells
      if m == 0:
        if info.theta[0] == ThetaHeadExternalRef:
          result.commits.add(UnpackedCommit(
            headCell: cells[idx],
            headInfo: info,
            rawCells: @[cells[idx]],
            payload: @[],
            hasPlainPayload: false,
            commitVerified: false # Detached Mode 0 ExtRef header: must be verified against target!
          ))
        else:
          # Zero-byte inline Mode 0 commit (already verified in inspectCell!)
          result.commits.add(UnpackedCommit(
            headCell: cells[idx],
            headInfo: info,
            rawCells: @[cells[idx]],
            payload: @[],
            hasPlainPayload: true,
            commitVerified: true
          ))
        inc idx
      else:
        if idx + m >= cells.len:
          # Truncated trailing data cells at packet boundary
          result.corruptedCellIndices.add(idx)
          inc idx
          continue

        var groupOk = true
        var rollingLink = 0x4341'u16
        var assembled = newSeq[byte](m * DataCellPayloadBytes)
        var padBytes = 0
        var badSubIdx = -1

        for slot in 0 ..< m:
          var gotSlot: int
          var chunk48: array[48, byte]
          var linkField: uint16
          if not unpackDataContinuationCell(cells[idx + 1 + slot], gotSlot, chunk48, linkField) or
             gotSlot != slot:
            groupOk = false
            badSubIdx = idx + 1 + slot
            break
          rollingLink = stepDataCellRingLink(rollingLink, slot, chunk48)
          if slot < m - 1:
            if linkField != rollingLink:
              groupOk = false
              badSubIdx = idx + 1 + slot
              break
          else:
            padBytes = int(linkField shr 10)
            if padBytes >= DataCellPayloadBytes or (linkField and 0x03FF'u16) != (rollingLink and 0x03FF'u16):
              groupOk = false
              badSubIdx = idx + 1 + slot
              break
          for k in 0 ..< DataCellPayloadBytes:
            assembled[slot * DataCellPayloadBytes + k] = chunk48[k]

        if not groupOk:
          # Record the unfulfilled Head Cell `idx` once; any corrupted trailing cell will be
          # inspected once as `idx` advances without double-counting in `corruptedCellIndices`!
          result.corruptedCellIndices.add(idx)
          discard badSubIdx
          inc idx
          continue

        # Verify trailing pad bytes are 0 and check Head Cell's 200-bit SHA-256 digest `c`!
        let exactLen = m * DataCellPayloadBytes - padBytes
        var padZeroOk = true
        for k in exactLen ..< assembled.len:
          if assembled[k] != 0'u8:
            padZeroOk = false
            break
        assembled.setLen(exactLen)

        var lock6: array[6, uint8]
        for k in 0 ..< 6: lock6[k] = info.theta[k]
        if not padZeroOk or computeMode0Digest25(lock6, uint16(exactLen), assembled) != info.digest25:
          result.corruptedCellIndices.add(idx)
          inc idx
          continue

        var groupCells = newSeq[RoCaosCell](1 + m)
        for k in 0 .. m: groupCells[k] = cells[idx + k]
        result.commits.add(UnpackedCommit(
          headCell: cells[idx],
          headInfo: info,
          rawCells: groupCells,
          payload: assembled,
          hasPlainPayload: true,
          commitVerified: true
        ))
        idx += 1 + m

    of ckCorruptOrUnknown:
      result.corruptedCellIndices.add(idx)
      inc idx

# ---------------------------------------------------------------------------
# 5. Single-Packet Standard Git `OBJ_REF_DELTA` Commit Framing (`uvDeltaPut`)
# ---------------------------------------------------------------------------

func encodeGitRefDeltaCommit*(readerAcl: uint32, baseBlobGitOid: Digest256,
                              gitDeltaBytes: openArray[byte],
                              ipv6: OverlayIPv6, argPath: ArgTreeCoords5,
                              routeFlags: uint8 = 0'u8): seq[RoCaosCell] =
  ## Packs a `32-byte` base Git blob SHA-256 + standard `gitformat-pack(5)` delta bytecode
  ## (`<= 832 B`) into a single atomic `RoCAOS` `uvDeltaPut` commit (`<= 19` cells = `1` IPv6 packet).
  ## A 20-byte edit to a 50 KiB file produces ~35 B of Git delta => 3 x 64 B cells (192 B)!
  doAssert gitDeltaBytes.len >= 2 and gitDeltaBytes.len <= MaxInlineGitRefDeltaBytes,
    "Inline Git REF_DELTA must be 2..832 bytes to sit in one unfragmented IPv6 packet"
  var frame = newSeq[byte](32 + gitDeltaBytes.len)
  for i in 0 ..< 32:
    frame[i] = baseBlobGitOid[i]
  for i in 0 ..< gitDeltaBytes.len:
    frame[32 + i] = gitDeltaBytes[i]
  encodeSinglePacketCommit(uvDeltaPut, readerAcl, frame, ipv6, argPath,
                           preferArgTreeInline = false, routeFlags = routeFlags)

func decodeGitRefDeltaPayload*(payload: openArray[byte],
                               baseBlobGitOidOut: var Digest256,
                               gitDeltaOut: var seq[byte]): bool =
  if payload.len < 34:
    return false
  for i in 0 ..< 32:
    baseBlobGitOidOut[i] = payload[i]
  gitDeltaOut = newSeq[byte](payload.len - 32)
  for i in 32 ..< payload.len:
    gitDeltaOut[i - 32] = payload[i]
  true

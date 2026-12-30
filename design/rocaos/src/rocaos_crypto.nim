## RoCAOS Cryptographic & Two-Gear Algebraic Primitives (Nim 2.2.6, Zero External Dependencies).
##
## Provides:
##   1. FIPS 180-4 SHA-256 (`Digest256`) with zero-heap stack fast-path.
##   2. Two-Gear `"Liquid -> Sealed"` Map Accumulators (`Cunningham-65521` & `Fermat-65537`):
##      - `LiquidRing16`: 16-lane hot-path prefix accumulator (2 SHA-256 blocks/entry vs 128 for SIS).
##      - `SolidSisRing1024`: >=128-bit `1,024`-lane SIS lattice seal expanding lanes `0..1023`
##        strictly over net surviving diffs since the previous seal, satisfying `pi(solid) == liquid`.
##   3. Non-Commutative Ordered AST / S-Expression Accumulator (`Sl2Matrix64`):
##      - `SL_2(F_{2^64 - 59})` determinant-1 2x2 matrices with portable 32-bit-limb `u128` reduction
##        and O(1) division-free inverse `(d, -b, -c, a) mod (2^64 - 59)` for deep AST substitution.
##   4. Cryptographic Overlay IPv6 (`fc00::/7` -> `fd00::/8` ULA) derivation from peer public keys
##      and Bram `(2x + b) mod 83` odd de Bruijn path folding for deep (>5-level) `ArgTree` paths.

import std/[hashes, strutils]

const
  LiquidLanes* = 16
  SolidLanes* = 1024
  PrimeCunningham65521* = 65521'u32
  PrimeFermat65537* = 65537'u32
  Prime64Sl2* = 0xFFFFFFFFFFFFFFC5'u64 ## 2^64 - 59 (largest 64-bit prime)

type
  Digest256* = array[32, byte]
  Digest160* = array[20, byte] ## Git SHA-1 object id (40 hex)
  OverlayIPv6* = array[16, byte]

  RingModulusKind* = enum
    rmkCunningham65521
    rmkFermat65537

  LiquidRing16* = object
    kind*: RingModulusKind
    modulus*: uint32
    lanes*: array[LiquidLanes, uint32]

  SolidSisRing1024* = object
    kind*: RingModulusKind
    modulus*: uint32
    lanes*: array[SolidLanes, uint32]

  RingDiffItem* = object
    key*: string
    sign*: int ## +1 for net addition, -1 for net removal
    valueDigest*: Digest256

  Sl2Matrix64* = object
    ## Element of SL_2(F_{2^64 - 59}) satisfying (a*d - b*c) mod (2^64 - 59) == 1.
    a*, b*, c*, d*: uint64

const K256: array[64, uint32] = [
  0x428a2f98'u32, 0x71374491'u32, 0xb5c0fbcf'u32, 0xe9b5dba5'u32,
  0x3956c25b'u32, 0x59f111f1'u32, 0x923f82a4'u32, 0xab1c5ed5'u32,
  0xd807aa98'u32, 0x12835b01'u32, 0x243185be'u32, 0x550c7dc3'u32,
  0x72be5d74'u32, 0x80deb1fe'u32, 0x9bdc06a7'u32, 0xc19bf174'u32,
  0xe49b69c1'u32, 0xefbe4786'u32, 0x0fc19dc6'u32, 0x240ca1cc'u32,
  0x2de92c6f'u32, 0x4a7484aa'u32, 0x5cb0a9dc'u32, 0x76f988da'u32,
  0x983e5152'u32, 0xa831c66d'u32, 0xb00327c8'u32, 0xbf597fc7'u32,
  0xc6e00bf3'u32, 0xd5a79147'u32, 0x06ca6351'u32, 0x14292967'u32,
  0x27b70a85'u32, 0x2e1b2138'u32, 0x4d2c6dfc'u32, 0x53380d13'u32,
  0x650a7354'u32, 0x766a0abb'u32, 0x81c2c92e'u32, 0x92722c85'u32,
  0xa2bfe8a1'u32, 0xa81a664b'u32, 0xc24b8b70'u32, 0xc76c51a3'u32,
  0xd192e819'u32, 0xd6990624'u32, 0xf40e3585'u32, 0x106aa070'u32,
  0x19a4c116'u32, 0x1e376c08'u32, 0x2748774c'u32, 0x34b0bcb5'u32,
  0x391c0cb3'u32, 0x4ed8aa4a'u32, 0x5b9cca4f'u32, 0x682e6ff3'u32,
  0x748f82ee'u32, 0x78a5636f'u32, 0x84c87814'u32, 0x8cc70208'u32,
  0x90befffa'u32, 0xa4506ceb'u32, 0xbef9a3f7'u32, 0xc67178f2'u32
]

func rotr32(x: uint32, n: uint32): uint32 {.inline.} =
  (x shr n) or (x shl (32'u32 - n))

func sha256CompressBlock(h: var array[8, uint32], blk: openArray[byte], off: int) {.inline.} =
  var w: array[64, uint32]
  for i in 0 ..< 16:
    let j = off + i * 4
    w[i] = (uint32(blk[j]) shl 24) or (uint32(blk[j + 1]) shl 16) or
           (uint32(blk[j + 2]) shl 8) or uint32(blk[j + 3])
  for i in 16 ..< 64:
    let s0 = rotr32(w[i - 15], 7) xor rotr32(w[i - 15], 18) xor (w[i - 15] shr 3)
    let s1 = rotr32(w[i - 2], 17) xor rotr32(w[i - 2], 19) xor (w[i - 2] shr 10)
    w[i] = w[i - 16] + s0 + w[i - 7] + s1

  var a = h[0]; var b = h[1]; var c = h[2]; var d = h[3]
  var e = h[4]; var f = h[5]; var g = h[6]; var hh = h[7]
  for i in 0 ..< 64:
    let s1 = rotr32(e, 6) xor rotr32(e, 11) xor rotr32(e, 25)
    let ch = (e and f) xor ((not e) and g)
    let temp1 = hh + s1 + ch + K256[i] + w[i]
    let s0 = rotr32(a, 2) xor rotr32(a, 13) xor rotr32(a, 22)
    let maj = (a and b) xor (a and c) xor (b and c)
    let temp2 = s0 + maj
    hh = g; g = f; f = e; e = d + temp1
    d = c; c = b; b = a; a = temp1 + temp2

  h[0] += a; h[1] += b; h[2] += c; h[3] += d
  h[4] += e; h[5] += f; h[6] += g; h[7] += hh

func sha256Digest*(data: openArray[byte]): Digest256 =
  var h: array[8, uint32] = [
    0x6a09e667'u32, 0xbb67ae85'u32, 0x3c6ef372'u32, 0xa54ff53a'u32,
    0x510e527f'u32, 0x9b05688c'u32, 0x1f83d9ab'u32, 0x5be0cd19'u32
  ]
  let msgLen = data.len
  let bitLen = uint64(msgLen) * 8'u64
  let totalLen = ((msgLen + 9 + 63) div 64) * 64

  if totalLen <= 256:
    var stackBuf: array[256, byte]
    for i in 0 ..< msgLen:
      stackBuf[i] = data[i]
    stackBuf[msgLen] = 0x80'u8
    for i in 0 ..< 8:
      stackBuf[totalLen - 8 + i] = byte((bitLen shr uint64((7 - i) * 8)) and 0xFF'u64)
    var off = 0
    while off < totalLen:
      sha256CompressBlock(h, stackBuf, off)
      off += 64
  else:
    var off = 0
    while off + 64 <= msgLen:
      sha256CompressBlock(h, data, off)
      off += 64
    let rem = msgLen - off
    let tailLen = if rem < 56: 64 else: 128
    var tailBuf: array[128, byte]
    for i in 0 ..< rem:
      tailBuf[i] = data[off + i]
    tailBuf[rem] = 0x80'u8
    for i in 0 ..< 8:
      tailBuf[tailLen - 8 + i] = byte((bitLen shr uint64((7 - i) * 8)) and 0xFF'u64)
    sha256CompressBlock(h, tailBuf, 0)
    if tailLen == 128:
      sha256CompressBlock(h, tailBuf, 64)

  for i in 0 ..< 8:
    result[i * 4 + 0] = byte((h[i] shr 24) and 0xFF'u32)
    result[i * 4 + 1] = byte((h[i] shr 16) and 0xFF'u32)
    result[i * 4 + 2] = byte((h[i] shr 8) and 0xFF'u32)
    result[i * 4 + 3] = byte(h[i] and 0xFF'u32)

func sha256String*(s: string): Digest256 =
  if s.len == 0:
    let empty: array[0, byte] = []
    return sha256Digest(empty)
  sha256Digest(s.toOpenArrayByte(0, s.high))

func digestToHex*(d: Digest256): string =
  const Hex = "0123456789abcdef"
  result = newString(64)
  for i in 0 ..< 32:
    let b = int(d[i])
    result[2 * i] = Hex[b shr 4]
    result[2 * i + 1] = Hex[b and 0xF]

func hexNibbleVal(ch: char): int {.inline.} =
  case ch
  of '0' .. '9': ord(ch) - ord('0')
  of 'a' .. 'f': ord(ch) - ord('a') + 10
  of 'A' .. 'F': ord(ch) - ord('A') + 10
  else: -1

func parseHexDigest256*(hexStr: string, outDigest: var Digest256): bool =
  if hexStr.len != 64:
    return false
  for i in 0 ..< 32:
    let hi = hexNibbleVal(hexStr[2 * i])
    let lo = hexNibbleVal(hexStr[2 * i + 1])
    if hi < 0 or lo < 0:
      return false
    outDigest[i] = byte((hi shl 4) or lo)
  true

func hash*(d: Digest256): Hash {.inline.} =
  ## `Digest256` is already a cryptographic 256-bit SHA-256 digest (or uniform mod-83 key);
  ## mix its four 64-bit words directly without byte-by-byte shifting.
  var w0, w1: uint64
  copyMem(addr w0, unsafeAddr d[0], 8)
  copyMem(addr w1, unsafeAddr d[16], 8)
  cast[Hash](w0 xor (w1 * 0x9E3779B97F4A7C15'u64))

# ---------------------------------------------------------------------------
# RFC 3174 SHA-1 (Git object ids only; no collision detection)
# ---------------------------------------------------------------------------

func rotl32(x: uint32, n: uint32): uint32 {.inline.} =
  (x shl n) or (x shr (32'u32 - n))

func sha1CompressBlock(h: var array[5, uint32], blk: openArray[byte], off: int) {.inline.} =
  var w: array[80, uint32]
  for i in 0 ..< 16:
    let j = off + i * 4
    w[i] = (uint32(blk[j]) shl 24) or (uint32(blk[j + 1]) shl 16) or
           (uint32(blk[j + 2]) shl 8) or uint32(blk[j + 3])
  for i in 16 ..< 80:
    w[i] = rotl32(w[i - 3] xor w[i - 8] xor w[i - 14] xor w[i - 16], 1)
  var a = h[0]; var b = h[1]; var c = h[2]; var d = h[3]; var e = h[4]
  for i in 0 ..< 80:
    var f, k: uint32
    if i < 20:
      f = (b and c) or ((not b) and d)
      k = 0x5a827999'u32
    elif i < 40:
      f = b xor c xor d
      k = 0x6ed9eba1'u32
    elif i < 60:
      f = (b and c) or (b and d) or (c and d)
      k = 0x8f1bbcdc'u32
    else:
      f = b xor c xor d
      k = 0xca62c1d6'u32
    let tmp = rotl32(a, 5) + f + e + k + w[i]
    e = d; d = c; c = rotl32(b, 30); b = a; a = tmp
  h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e

func sha1Digest*(data: openArray[byte]): Digest160 =
  var h: array[5, uint32] = [
    0x67452301'u32, 0xefcdab89'u32, 0x98badcfe'u32, 0x10325476'u32, 0xc3d2e1f0'u32
  ]
  let msgLen = data.len
  let bitLen = uint64(msgLen) * 8'u64
  var off = 0
  while off + 64 <= msgLen:
    sha1CompressBlock(h, data, off)
    off += 64
  let rem = msgLen - off
  let tailLen = if rem < 56: 64 else: 128
  var tailBuf: array[128, byte]
  for i in 0 ..< rem:
    tailBuf[i] = data[off + i]
  tailBuf[rem] = 0x80'u8
  for i in 0 ..< 8:
    tailBuf[tailLen - 8 + i] = byte((bitLen shr uint64((7 - i) * 8)) and 0xFF'u64)
  sha1CompressBlock(h, tailBuf, 0)
  if tailLen == 128:
    sha1CompressBlock(h, tailBuf, 64)
  for i in 0 ..< 5:
    result[i * 4 + 0] = byte((h[i] shr 24) and 0xFF'u32)
    result[i * 4 + 1] = byte((h[i] shr 16) and 0xFF'u32)
    result[i * 4 + 2] = byte((h[i] shr 8) and 0xFF'u32)
    result[i * 4 + 3] = byte(h[i] and 0xFF'u32)

func digest160ToHex*(d: Digest160): string =
  const Hex = "0123456789abcdef"
  result = newString(40)
  for i in 0 ..< 20:
    let b = int(d[i])
    result[2 * i] = Hex[b shr 4]
    result[2 * i + 1] = Hex[b and 0xF]

func parseHexDigest160*(hexStr: string, outDigest: var Digest160): bool =
  if hexStr.len != 40:
    return false
  for i in 0 ..< 20:
    let hi = hexNibbleVal(hexStr[2 * i])
    let lo = hexNibbleVal(hexStr[2 * i + 1])
    if hi < 0 or lo < 0:
      return false
    outDigest[i] = byte((hi shl 4) or lo)
  true

func hash*(d: Digest160): Hash {.inline.} =
  var w0, w1: uint64
  copyMem(addr w0, unsafeAddr d[0], 8)
  copyMem(addr w1, unsafeAddr d[12], 8)
  cast[Hash](w0 xor (w1 * 0x9E3779B97F4A7C15'u64))

# ---------------------------------------------------------------------------
# 1. Two-Gear `"Liquid -> Sealed"` Homomorphic Map Rings (`Cunningham-65521` & `Fermat-65537`)
# ---------------------------------------------------------------------------

func modulusForKind*(kind: RingModulusKind): uint32 {.inline.} =
  case kind
  of rmkCunningham65521: PrimeCunningham65521
  of rmkFermat65537: PrimeFermat65537

func initLiquidRing16*(kind: RingModulusKind = rmkCunningham65521): LiquidRing16 =
  result.kind = kind
  result.modulus = modulusForKind(kind)

func initSolidSisRing1024*(kind: RingModulusKind = rmkCunningham65521): SolidSisRing1024 =
  result.kind = kind
  result.modulus = modulusForKind(kind)

func expandRingBlock8(modulus: uint32, blkIdx: uint32, key: string,
                      valueDigest: Digest256): array[8, uint32] {.inline.} =
  ## Domain-separated 8-lane block expansion shared identically between Liquid (blocks 0..1)
  ## and Solid SIS (blocks 0..127), guaranteeing `pi(SolidSisRing1024) == LiquidRing16`!
  const dom = "rocaos:ring:v1:"
  let total = dom.len + 4 + key.len + 1 + 32
  var h: Digest256
  if total <= 192:
    var stackBuf: array[192, byte]
    var p = 0
    for ch in dom: stackBuf[p] = byte(ord(ch)); inc p
    stackBuf[p] = byte((blkIdx shr 24) and 0xFF'u32); inc p
    stackBuf[p] = byte((blkIdx shr 16) and 0xFF'u32); inc p
    stackBuf[p] = byte((blkIdx shr 8) and 0xFF'u32); inc p
    stackBuf[p] = byte(blkIdx and 0xFF'u32); inc p
    for ch in key: stackBuf[p] = byte(ord(ch)); inc p
    stackBuf[p] = 0'u8; inc p
    for b in valueDigest: stackBuf[p] = b; inc p
    h = sha256Digest(stackBuf.toOpenArray(0, total - 1))
  else:
    var buf = newSeq[byte](total)
    var p = 0
    for ch in dom: buf[p] = byte(ord(ch)); inc p
    buf[p] = byte((blkIdx shr 24) and 0xFF'u32); inc p
    buf[p] = byte((blkIdx shr 16) and 0xFF'u32); inc p
    buf[p] = byte((blkIdx shr 8) and 0xFF'u32); inc p
    buf[p] = byte(blkIdx and 0xFF'u32); inc p
    for ch in key: buf[p] = byte(ord(ch)); inc p
    buf[p] = 0'u8; inc p
    for b in valueDigest: buf[p] = b; inc p
    h = sha256Digest(buf)
  for k in 0 ..< 8:
    let b = k * 4
    let word = (uint32(h[b]) shl 24) or (uint32(h[b + 1]) shl 16) or
               (uint32(h[b + 2]) shl 8) or uint32(h[b + 3])
    result[k] = word mod modulus

func addModRing(a, b, m: uint32): uint32 {.inline.} =
  let s = uint64(a) + uint64(b)
  uint32(if s >= uint64(m): s - uint64(m) else: s)

func subModRing(a, b, m: uint32): uint32 {.inline.} =
  if a >= b: a - b else: m - (b - a)

proc addEntry*(ring: var LiquidRing16, key: string, valueDigest: Digest256) =
  for blk in 0'u32 .. 1'u32:
    let w = expandRingBlock8(ring.modulus, blk, key, valueDigest)
    for k in 0 ..< 8:
      let lane = int(blk) * 8 + k
      ring.lanes[lane] = addModRing(ring.lanes[lane], w[k], ring.modulus)

proc removeEntry*(ring: var LiquidRing16, key: string, valueDigest: Digest256) =
  for blk in 0'u32 .. 1'u32:
    let w = expandRingBlock8(ring.modulus, blk, key, valueDigest)
    for k in 0 ..< 8:
      let lane = int(blk) * 8 + k
      ring.lanes[lane] = subModRing(ring.lanes[lane], w[k], ring.modulus)

func composeDisjoint*(a, b: LiquidRing16): LiquidRing16 =
  doAssert a.kind == b.kind
  result.kind = a.kind
  result.modulus = a.modulus
  for i in 0 ..< LiquidLanes:
    result.lanes[i] = addModRing(a.lanes[i], b.lanes[i], a.modulus)

func liquidRingCheck16*(ring: LiquidRing16): array[16, byte] =
  ## Compresses the 16-lane liquid ring into a 128-bit (`16-byte`) phase check for Mode 4 cells.
  var raw: array[LiquidLanes * 4, byte]
  for i in 0 ..< LiquidLanes:
    let v = ring.lanes[i]
    raw[4 * i + 0] = byte((v shr 24) and 0xFF'u32)
    raw[4 * i + 1] = byte((v shr 16) and 0xFF'u32)
    raw[4 * i + 2] = byte((v shr 8) and 0xFF'u32)
    raw[4 * i + 3] = byte(v and 0xFF'u32)
  let h = sha256Digest(raw)
  for i in 0 ..< 16: result[i] = h[i]

func projectSolidToLiquid*(solid: SolidSisRing1024): LiquidRing16 =
  ## Prefix projection `pi: F_q^1024 -> F_q^16` restricting a sealed checkpoint back to liquid lanes 0..15.
  result.kind = solid.kind
  result.modulus = solid.modulus
  for i in 0 ..< LiquidLanes:
    result.lanes[i] = solid.lanes[i]

proc applyNetDiffsToSolid*(solid: var SolidSisRing1024, netDiffs: openArray[RingDiffItem]) =
  ## Lazily expands all 1,024 SIS lanes (`128` SHA-256 blocks) ONLY across net surviving diffs!
  ## Scratch files created & deleted (or overwritten N times) collapse to 0 or 1 net diff here.
  for item in netDiffs:
    if item.sign == 0:
      continue
    for blk in 0'u32 ..< uint32(SolidLanes div 8):
      let w = expandRingBlock8(solid.modulus, blk, item.key, item.valueDigest)
      let base = int(blk) * 8
      if item.sign > 0:
        for k in 0 ..< 8:
          solid.lanes[base + k] = addModRing(solid.lanes[base + k], w[k], solid.modulus)
      else:
        for k in 0 ..< 8:
          solid.lanes[base + k] = subModRing(solid.lanes[base + k], w[k], solid.modulus)

func serializeSolidRing*(solid: SolidSisRing1024): seq[byte] =
  result = newSeq[byte](4 + SolidLanes * 4)
  let m = solid.modulus
  result[0] = byte((m shr 24) and 0xFF'u32)
  result[1] = byte((m shr 16) and 0xFF'u32)
  result[2] = byte((m shr 8) and 0xFF'u32)
  result[3] = byte(m and 0xFF'u32)
  for i in 0 ..< SolidLanes:
    let v = solid.lanes[i]
    let off = 4 + i * 4
    result[off + 0] = byte((v shr 24) and 0xFF'u32)
    result[off + 1] = byte((v shr 16) and 0xFF'u32)
    result[off + 2] = byte((v shr 8) and 0xFF'u32)
    result[off + 3] = byte(v and 0xFF'u32)

# ---------------------------------------------------------------------------
# 2. Non-Commutative `SL_2(F_{2^64 - 59})` Ordered AST / S-Expression Ring
# ---------------------------------------------------------------------------

func reduceP64*(x: uint64): uint64 {.inline.} =
  if x >= Prime64Sl2: x - Prime64Sl2 else: x

func addModP64*(a, b: uint64): uint64 {.inline.} =
  ## Overflow-free `(a + b) mod (2^64 - 59)` for arbitrary `uint64` inputs.
  let ra = reduceP64(a)
  let rb = reduceP64(b)
  let gap = Prime64Sl2 - rb
  if ra >= gap: ra - gap else: ra + rb

func negModP64*(a: uint64): uint64 {.inline.} =
  let ra = reduceP64(a)
  if ra == 0'u64: 0'u64 else: Prime64Sl2 - ra

func subModP64*(a, b: uint64): uint64 {.inline.} =
  addModP64(a, negModP64(b))

func mul128Portable(a, b: uint64): tuple[hi, lo: uint64] {.inline.} =
  ## Exact 128-bit unsigned product in pure portable Nim (CTFE + all C targets, zero UB).
  let a0 = a and 0xFFFFFFFF'u64
  let a1 = a shr 32
  let b0 = b and 0xFFFFFFFF'u64
  let b1 = b shr 32

  let p0 = a0 * b0
  let m1 = a0 * b1
  let m2 = a1 * b0
  var p2 = a1 * b1

  let mid = m1 + m2
  if mid < m1:
    p2 += (1'u64 shl 32)

  let lo = p0 + (mid shl 32)
  if lo < p0:
    p2 += 1'u64
  let hi = p2 + (mid shr 32)
  (hi, lo)

func mulModP64*(a, b: uint64): uint64 {.inline.} =
  ## Exact `(a * b) mod (2^64 - 59)` using `2^64 === 59 (mod 2^64 - 59)`.
  let (hi, lo) = mul128Portable(a, b)
  let (cHi, cLo) = mul128Portable(hi, 59'u64) ## Note: cHi <= 58 always!
  let s1 = addModP64(reduceP64(lo), reduceP64(cLo))
  addModP64(s1, cHi * 59'u64)

func sl2Identity*(): Sl2Matrix64 {.inline.} =
  Sl2Matrix64(a: 1'u64, b: 0'u64, c: 0'u64, d: 1'u64)

func sl2Determinant*(m: Sl2Matrix64): uint64 {.inline.} =
  subModP64(mulModP64(m.a, m.d), mulModP64(m.b, m.c))

func sl2Mul*(x, y: Sl2Matrix64): Sl2Matrix64 {.inline.} =
  Sl2Matrix64(
    a: addModP64(mulModP64(x.a, y.a), mulModP64(x.b, y.c)),
    b: addModP64(mulModP64(x.a, y.b), mulModP64(x.b, y.d)),
    c: addModP64(mulModP64(x.c, y.a), mulModP64(x.d, y.c)),
    d: addModP64(mulModP64(x.c, y.b), mulModP64(x.d, y.d))
  )

func sl2Inverse*(m: Sl2Matrix64): Sl2Matrix64 {.inline.} =
  ## < 1 ns division-free matrix inverse in SL_2(F_p): det(m) == 1 => m^-1 = [[d, -b], [-c, a]]!
  Sl2Matrix64(
    a: m.d,
    b: negModP64(m.b),
    c: negModP64(m.c),
    d: m.a
  )

func sl2ShearPair(u, v: uint64): Sl2Matrix64 {.inline.} =
  ## [[1, u], [0, 1]] * [[1, 0], [v, 1]] = [[1 + u*v, u], [v, 1]], algebraically det == 1!
  Sl2Matrix64(
    a: addModP64(1'u64, mulModP64(u, v)),
    b: u,
    c: v,
    d: 1'u64
  )

func readU64BE(d: Digest256, off: int): uint64 {.inline.} =
  for i in 0 ..< 8:
    result = (result shl 8) or uint64(d[off + i])

func sl2FromBytes*(data: openArray[byte]): Sl2Matrix64 =
  ## Maps any AST token / chunk digest to a dense non-commutative determinant-1 generator in SL_2(F_{2^64-59}).
  var buf = newSeq[byte](16 + data.len)
  const dom = "rocaos:sl2:gen1:"
  for i in 0 ..< 16: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< data.len: buf[16 + i] = data[i]
  let h = sha256Digest(buf)
  let u1 = addModP64(1'u64, readU64BE(h, 0) mod (Prime64Sl2 - 1'u64))
  let v1 = addModP64(1'u64, readU64BE(h, 8) mod (Prime64Sl2 - 1'u64))
  let u2 = addModP64(1'u64, readU64BE(h, 16) mod (Prime64Sl2 - 1'u64))
  let v2 = addModP64(1'u64, readU64BE(h, 24) mod (Prime64Sl2 - 1'u64))
  sl2Mul(sl2ShearPair(u1, v1), sl2ShearPair(u2, v2))

func sl2FromToken*(token: string): Sl2Matrix64 =
  if token.len == 0:
    let empty: array[0, byte] = []
    return sl2FromBytes(empty)
  sl2FromBytes(token.toOpenArrayByte(0, token.high))

func sl2SpliceSubexpr*(whole, prefix, oldSub, newSub: Sl2Matrix64): Sl2Matrix64 {.inline.} =
  ## Given `whole = prefix * oldSub * suffix`, computes `prefix * newSub * suffix` in O(1)
  ## without knowing or re-scanning `suffix`:
  ##   suffix = (prefix * oldSub)^-1 * whole  =>  result = prefix * newSub * (prefix * oldSub)^-1 * whole!
  let leftOldInv = sl2Inverse(sl2Mul(prefix, oldSub))
  let suffix = sl2Mul(leftOldInv, whole)
  sl2Mul(sl2Mul(prefix, newSub), suffix)

func sl2Digest16*(m: Sl2Matrix64): array[16, byte] =
  var raw: array[32, byte]
  let words = [m.a, m.b, m.c, m.d]
  for wIdx, w in words:
    for j in 0 ..< 8:
      raw[wIdx * 8 + j] = byte((w shr uint64((7 - j) * 8)) and 0xFF'u64)
  let h = sha256Digest(raw)
  for i in 0 ..< 16: result[i] = h[i]

# ---------------------------------------------------------------------------
# 3. Cryptographic Overlay IPv6 (`fc00::/7` -> `fd00::/8` ULA) & Deep Path Folding
# ---------------------------------------------------------------------------

func deriveOverlayIpv6*(peerPubKey: openArray[byte], subnetId: uint16 = 0'u16): OverlayIPv6 =
  ## Derives an unforgeable cryptographic `fd00::/8` (`fc00::/7` ULA) Overlay IPv6 address from
  ## a peer/coglet Ed25519 public key so provenance survives Wi-Fi/5G & cross-host Cogora migrations.
  var buf = newSeq[byte](16 + peerPubKey.len)
  const dom = "rocaos:ula:ipv6:"
  for i in 0 ..< 16: buf[i] = byte(ord(dom[i]))
  for i in 0 ..< peerPubKey.len: buf[16 + i] = peerPubKey[i]
  let h = sha256Digest(buf)
  result[0] = 0xFD'u8 ## RFC 4193 locally assigned / cryptographic overlay prefix in fc00::/7
  for i in 1 .. 5:
    result[i] = h[i]  ## 40-bit cryptographic Global ID
  result[6] = byte((subnetId shr 8) and 0xFF'u16)
  result[7] = byte(subnetId and 0xFF'u16)
  for i in 8 .. 15:
    result[i] = h[8 + i] ## 64-bit cryptographic Interface ID

func formatIpv6*(ip: OverlayIPv6): string =
  const Hex = "0123456789abcdef"
  var groups: array[8, string]
  for g in 0 ..< 8:
    let hi = int(ip[2 * g])
    let lo = int(ip[2 * g + 1])
    var s = newString(4)
    s[0] = Hex[hi shr 4]
    s[1] = Hex[hi and 0xF]
    s[2] = Hex[lo shr 4]
    s[3] = Hex[lo and 0xF]
    groups[g] = s
  groups.join(":")

func foldDeepArgTreePath*(segments: openArray[int], modulus: int = 83): array[5, uint8] =
  ## Maps hierarchical ArgTree paths of arbitrary depth into 5 rotary base-83 coordinates:
  ##   - Levels 0..3 are preserved explicitly for direct O(1) prefix / LCA inspection.
  ##   - If depth <= 5, level 4 holds `segments[4]`.
  ##   - If depth > 5, levels `4 ..< segments.len` fold via Bram's odd `(2 * acc + seg + 1) mod 83`
  ##     step (`gcd(2, 83) = 1`), so earlier segments never shift out into the kernel!
  for i in 0 ..< min(4, segments.len):
    var r = segments[i] mod modulus
    if r < 0: r += modulus
    result[i] = uint8(r)
  if segments.len == 5:
    var r = segments[4] mod modulus
    if r < 0: r += modulus
    result[4] = uint8(r)
  elif segments.len > 5:
    var acc = 0
    for idx in 4 ..< segments.len:
      var seg = segments[idx] mod modulus
      if seg < 0: seg += modulus
      acc = (2 * acc + seg + 1) mod modulus
    result[4] = uint8(acc)

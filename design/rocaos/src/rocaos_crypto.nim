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

# ---------------------------------------------------------------------------
# 4. Pure Zero-Dependency FIPS 202 `Keccak-f[1600]` (`SHAKE128` / `SHAKE256`)
# ---------------------------------------------------------------------------

const
  Shake128RateBytes* = 168
  Shake256RateBytes* = 136

  KeccakRoundConstants: array[24, uint64] = [
    0x0000000000000001'u64, 0x0000000000008082'u64, 0x800000000000808a'u64, 0x8000000080008000'u64,
    0x000000000000808b'u64, 0x0000000080000001'u64, 0x8000000080008081'u64, 0x8000000000008009'u64,
    0x000000000000008a'u64, 0x0000000000000088'u64, 0x0000000080008009'u64, 0x000000008000000a'u64,
    0x000000008000808b'u64, 0x800000000000008b'u64, 0x8000000000008089'u64, 0x8000000000008003'u64,
    0x8000000000008002'u64, 0x8000000000000080'u64, 0x000000000000800a'u64, 0x800000008000000a'u64,
    0x8000000080008081'u64, 0x8000000000008080'u64, 0x0000000080000001'u64, 0x8000000080008008'u64
  ]

type
  ShakeXofState* = object
    state*: array[25, uint64]
    buf*: array[Shake128RateBytes, byte]
    rate*: int
    pos*: int
    squeezing*: bool

func rotl64(x: uint64, n: uint64): uint64 {.inline.} =
  (x shl n) or (x shr (64'u64 - n))

func loadU64LE(src: openArray[byte], off: int): uint64 {.inline.} =
  uint64(src[off]) or
  (uint64(src[off + 1]) shl 8) or
  (uint64(src[off + 2]) shl 16) or
  (uint64(src[off + 3]) shl 24) or
  (uint64(src[off + 4]) shl 32) or
  (uint64(src[off + 5]) shl 40) or
  (uint64(src[off + 6]) shl 48) or
  (uint64(src[off + 7]) shl 56)

func storeU64LE(dst: var openArray[byte], off: int, v: uint64) {.inline.} =
  dst[off]     = byte(v and 0xFF'u64)
  dst[off + 1] = byte((v shr 8) and 0xFF'u64)
  dst[off + 2] = byte((v shr 16) and 0xFF'u64)
  dst[off + 3] = byte((v shr 24) and 0xFF'u64)
  dst[off + 4] = byte((v shr 32) and 0xFF'u64)
  dst[off + 5] = byte((v shr 40) and 0xFF'u64)
  dst[off + 6] = byte((v shr 48) and 0xFF'u64)
  dst[off + 7] = byte((v shr 56) and 0xFF'u64)

{.push checks: off.}
func keccakF1600*(a: var array[25, uint64]) =
  var a00 = a[0];  var a01 = a[1];  var a02 = a[2];  var a03 = a[3];  var a04 = a[4]
  var a05 = a[5];  var a06 = a[6];  var a07 = a[7];  var a08 = a[8];  var a09 = a[9]
  var a10 = a[10]; var a11 = a[11]; var a12 = a[12]; var a13 = a[13]; var a14 = a[14]
  var a15 = a[15]; var a16 = a[16]; var a17 = a[17]; var a18 = a[18]; var a19 = a[19]
  var a20 = a[20]; var a21 = a[21]; var a22 = a[22]; var a23 = a[23]; var a24 = a[24]

  for round in 0 ..< 24:
    # Theta
    let c0 = a00 xor a05 xor a10 xor a15 xor a20
    let c1 = a01 xor a06 xor a11 xor a16 xor a21
    let c2 = a02 xor a07 xor a12 xor a17 xor a22
    let c3 = a03 xor a08 xor a13 xor a18 xor a23
    let c4 = a04 xor a09 xor a14 xor a19 xor a24

    let d0 = c4 xor rotl64(c1, 1)
    let d1 = c0 xor rotl64(c2, 1)
    let d2 = c1 xor rotl64(c3, 1)
    let d3 = c2 xor rotl64(c4, 1)
    let d4 = c3 xor rotl64(c0, 1)

    a00 = a00 xor d0; a05 = a05 xor d0; a10 = a10 xor d0; a15 = a15 xor d0; a20 = a20 xor d0
    a01 = a01 xor d1; a06 = a06 xor d1; a11 = a11 xor d1; a16 = a16 xor d1; a21 = a21 xor d1
    a02 = a02 xor d2; a07 = a07 xor d2; a12 = a12 xor d2; a17 = a17 xor d2; a22 = a22 xor d2
    a03 = a03 xor d3; a08 = a08 xor d3; a13 = a13 xor d3; a18 = a18 xor d3; a23 = a23 xor d3
    a04 = a04 xor d4; a09 = a09 xor d4; a14 = a14 xor d4; a19 = a19 xor d4; a24 = a24 xor d4

    # Rho & Pi
    let b00 = a00
    let b10 = rotl64(a01, 1)
    let b20 = rotl64(a02, 62)
    let b05 = rotl64(a03, 28)
    let b15 = rotl64(a04, 27)

    let b16 = rotl64(a05, 36)
    let b01 = rotl64(a06, 44)
    let b11 = rotl64(a07, 6)
    let b21 = rotl64(a08, 55)
    let b06 = rotl64(a09, 20)

    let b07 = rotl64(a10, 3)
    let b17 = rotl64(a11, 10)
    let b02 = rotl64(a12, 43)
    let b12 = rotl64(a13, 25)
    let b22 = rotl64(a14, 39)

    let b23 = rotl64(a15, 41)
    let b08 = rotl64(a16, 45)
    let b18 = rotl64(a17, 15)
    let b03 = rotl64(a18, 21)
    let b13 = rotl64(a19, 8)

    let b14 = rotl64(a20, 18)
    let b24 = rotl64(a21, 2)
    let b09 = rotl64(a22, 61)
    let b19 = rotl64(a23, 56)
    let b04 = rotl64(a24, 14)

    # Chi
    a00 = b00 xor ((not b01) and b02)
    a01 = b01 xor ((not b02) and b03)
    a02 = b02 xor ((not b03) and b04)
    a03 = b03 xor ((not b04) and b00)
    a04 = b04 xor ((not b00) and b01)

    a05 = b05 xor ((not b06) and b07)
    a06 = b06 xor ((not b07) and b08)
    a07 = b07 xor ((not b08) and b09)
    a08 = b08 xor ((not b09) and b05)
    a09 = b09 xor ((not b05) and b06)

    a10 = b10 xor ((not b11) and b12)
    a11 = b11 xor ((not b12) and b13)
    a12 = b12 xor ((not b13) and b14)
    a13 = b13 xor ((not b14) and b10)
    a14 = b14 xor ((not b10) and b11)

    a15 = b15 xor ((not b16) and b17)
    a16 = b16 xor ((not b17) and b18)
    a17 = b17 xor ((not b18) and b19)
    a18 = b18 xor ((not b19) and b15)
    a19 = b19 xor ((not b15) and b16)

    a20 = b20 xor ((not b21) and b22)
    a21 = b21 xor ((not b22) and b23)
    a22 = b22 xor ((not b23) and b24)
    a23 = b23 xor ((not b24) and b20)
    a24 = b24 xor ((not b20) and b21)

    # Iota
    a00 = a00 xor KeccakRoundConstants[round]

  a[0] = a00;  a[1] = a01;  a[2] = a02;  a[3] = a03;  a[4] = a04
  a[5] = a05;  a[6] = a06;  a[7] = a07;  a[8] = a08;  a[9] = a09
  a[10] = a10; a[11] = a11; a[12] = a12; a[13] = a13; a[14] = a14
  a[15] = a15; a[16] = a16; a[17] = a17; a[18] = a18; a[19] = a19
  a[20] = a20; a[21] = a21; a[22] = a22; a[23] = a23; a[24] = a24
{.pop.}

# ---------------------------------------------------------------------------
# 4-way interleaved `Keccak-f[1600]` (portable Nim, no intrinsics or inline asm)
# ---------------------------------------------------------------------------

type
  Keccak4State* = array[25, array[4, uint64]]
    ## Four states, word-interleaved: `s[word][lane]`. The C compiler vectorizes the per-round
    ## loop over `lane` to whatever its target has (SSE2 / NEON pairs by default, AVX2 `ymm` with
    ## `-mavx2`). The `[lane][word]` layout does not vectorize.

{.push checks: off.}
func keccakF1600x4Interleaved*(a: var Keccak4State) =
  ## Same permutation as `keccakF1600`, applied to all four lanes.
  for round in 0 ..< 24:
    for l in 0 ..< 4:
      # Theta
      let c0 = a[ 0][l] xor a[ 5][l] xor a[10][l] xor a[15][l] xor a[20][l]
      let c1 = a[ 1][l] xor a[ 6][l] xor a[11][l] xor a[16][l] xor a[21][l]
      let c2 = a[ 2][l] xor a[ 7][l] xor a[12][l] xor a[17][l] xor a[22][l]
      let c3 = a[ 3][l] xor a[ 8][l] xor a[13][l] xor a[18][l] xor a[23][l]
      let c4 = a[ 4][l] xor a[ 9][l] xor a[14][l] xor a[19][l] xor a[24][l]
      let d0 = c4 xor rotl64(c1, 1)
      let d1 = c0 xor rotl64(c2, 1)
      let d2 = c1 xor rotl64(c3, 1)
      let d3 = c2 xor rotl64(c4, 1)
      let d4 = c3 xor rotl64(c0, 1)
      # Rho & Pi
      let b00 = a[ 0][l] xor d0
      let b10 = rotl64(a[ 1][l] xor d1, 1)
      let b20 = rotl64(a[ 2][l] xor d2, 62)
      let b05 = rotl64(a[ 3][l] xor d3, 28)
      let b15 = rotl64(a[ 4][l] xor d4, 27)
      let b16 = rotl64(a[ 5][l] xor d0, 36)
      let b01 = rotl64(a[ 6][l] xor d1, 44)
      let b11 = rotl64(a[ 7][l] xor d2, 6)
      let b21 = rotl64(a[ 8][l] xor d3, 55)
      let b06 = rotl64(a[ 9][l] xor d4, 20)
      let b07 = rotl64(a[10][l] xor d0, 3)
      let b17 = rotl64(a[11][l] xor d1, 10)
      let b02 = rotl64(a[12][l] xor d2, 43)
      let b12 = rotl64(a[13][l] xor d3, 25)
      let b22 = rotl64(a[14][l] xor d4, 39)
      let b23 = rotl64(a[15][l] xor d0, 41)
      let b08 = rotl64(a[16][l] xor d1, 45)
      let b18 = rotl64(a[17][l] xor d2, 15)
      let b03 = rotl64(a[18][l] xor d3, 21)
      let b13 = rotl64(a[19][l] xor d4, 8)
      let b14 = rotl64(a[20][l] xor d0, 18)
      let b24 = rotl64(a[21][l] xor d1, 2)
      let b09 = rotl64(a[22][l] xor d2, 61)
      let b19 = rotl64(a[23][l] xor d3, 56)
      let b04 = rotl64(a[24][l] xor d4, 14)
      # Chi
      a[ 0][l] = b00 xor ((not b01) and b02)
      a[ 1][l] = b01 xor ((not b02) and b03)
      a[ 2][l] = b02 xor ((not b03) and b04)
      a[ 3][l] = b03 xor ((not b04) and b00)
      a[ 4][l] = b04 xor ((not b00) and b01)
      a[ 5][l] = b05 xor ((not b06) and b07)
      a[ 6][l] = b06 xor ((not b07) and b08)
      a[ 7][l] = b07 xor ((not b08) and b09)
      a[ 8][l] = b08 xor ((not b09) and b05)
      a[ 9][l] = b09 xor ((not b05) and b06)
      a[10][l] = b10 xor ((not b11) and b12)
      a[11][l] = b11 xor ((not b12) and b13)
      a[12][l] = b12 xor ((not b13) and b14)
      a[13][l] = b13 xor ((not b14) and b10)
      a[14][l] = b14 xor ((not b10) and b11)
      a[15][l] = b15 xor ((not b16) and b17)
      a[16][l] = b16 xor ((not b17) and b18)
      a[17][l] = b17 xor ((not b18) and b19)
      a[18][l] = b18 xor ((not b19) and b15)
      a[19][l] = b19 xor ((not b15) and b16)
      a[20][l] = b20 xor ((not b21) and b22)
      a[21][l] = b21 xor ((not b22) and b23)
      a[22][l] = b22 xor ((not b23) and b24)
      a[23][l] = b23 xor ((not b24) and b20)
      a[24][l] = b24 xor ((not b20) and b21)
      # Iota
      a[ 0][l] = a[ 0][l] xor KeccakRoundConstants[round]
{.pop.}

func keccakF1600x4*(states: var array[4, array[25, uint64]]) =
  ## `keccakF1600` on four independent states at once.
  var a: Keccak4State
  for i in 0 ..< 25:
    for l in 0 ..< 4:
      a[i][l] = states[l][i]
  keccakF1600x4Interleaved(a)
  for i in 0 ..< 25:
    for l in 0 ..< 4:
      states[l][i] = a[i][l]

func initShake128*(): ShakeXofState {.inline.} =
  result.rate = Shake128RateBytes
  result.pos = 0
  result.squeezing = false

func initShake256*(): ShakeXofState {.inline.} =
  result.rate = Shake256RateBytes
  result.pos = 0
  result.squeezing = false

func xorRateBlock(state: var array[25, uint64], src: openArray[byte], off, rateBytes: int) {.inline.} =
  let lanes = rateBytes shr 3
  for i in 0 ..< lanes:
    state[i] = state[i] xor loadU64LE(src, off + (i shl 3))

func extractRateBlock(state: array[25, uint64], dst: var array[Shake128RateBytes, byte], rateBytes: int) {.inline.} =
  let lanes = rateBytes shr 3
  for i in 0 ..< lanes:
    storeU64LE(dst, i shl 3, state[i])

func absorb*(st: var ShakeXofState, bytes: openArray[byte]) =
  doAssert not st.squeezing, "Cannot absorb into finalized ShakeXofState"
  var idx = 0
  let n = bytes.len
  if st.pos > 0 and st.pos + n >= st.rate:
    let take = st.rate - st.pos
    for i in 0 ..< take:
      st.buf[st.pos + i] = bytes[i]
    xorRateBlock(st.state, st.buf, 0, st.rate)
    keccakF1600(st.state)
    st.pos = 0
    idx = take
  while idx + st.rate <= n:
    xorRateBlock(st.state, bytes, idx, st.rate)
    keccakF1600(st.state)
    idx += st.rate
  while idx < n:
    st.buf[st.pos] = bytes[idx]
    inc st.pos
    inc idx

func absorbString*(st: var ShakeXofState, s: string) {.inline.} =
  if s.len > 0:
    st.absorb(s.toOpenArrayByte(0, s.high))

func absorbByte*(st: var ShakeXofState, b: byte) {.inline.} =
  let arr = [b]
  st.absorb(arr)

func finalizeAbsorb*(st: var ShakeXofState) =
  if st.squeezing:
    return
  for i in st.pos ..< st.rate:
    st.buf[i] = 0'u8
  st.buf[st.pos] = st.buf[st.pos] xor 0x1F'u8
  st.buf[st.rate - 1] = st.buf[st.rate - 1] xor 0x80'u8
  xorRateBlock(st.state, st.buf, 0, st.rate)
  keccakF1600(st.state)
  extractRateBlock(st.state, st.buf, st.rate)
  st.pos = 0
  st.squeezing = true

func squeeze*(st: var ShakeXofState, outBuf: var openArray[byte]) =
  if not st.squeezing:
    st.finalizeAbsorb()
  var idx = 0
  let n = outBuf.len
  while idx < n:
    if st.pos == st.rate:
      keccakF1600(st.state)
      extractRateBlock(st.state, st.buf, st.rate)
      st.pos = 0
    let avail = st.rate - st.pos
    let take = min(avail, n - idx)
    for i in 0 ..< take:
      outBuf[idx + i] = st.buf[st.pos + i]
    st.pos += take
    idx += take

func squeezeU32LE*(st: var ShakeXofState): uint32 {.inline.} =
  if not st.squeezing:
    st.finalizeAbsorb()
  if st.pos + 4 <= st.rate:
    let p = st.pos
    result = uint32(st.buf[p]) or
             (uint32(st.buf[p + 1]) shl 8) or
             (uint32(st.buf[p + 2]) shl 16) or
             (uint32(st.buf[p + 3]) shl 24)
    st.pos = p + 4
  else:
    var raw: array[4, byte]
    st.squeeze(raw)
    result = uint32(raw[0]) or (uint32(raw[1]) shl 8) or
             (uint32(raw[2]) shl 16) or (uint32(raw[3]) shl 24)

func squeezeU64LE*(st: var ShakeXofState): uint64 {.inline.} =
  if not st.squeezing:
    st.finalizeAbsorb()
  if st.pos + 8 <= st.rate:
    result = loadU64LE(st.buf, st.pos)
    st.pos += 8
  else:
    var raw: array[8, byte]
    st.squeeze(raw)
    result = loadU64LE(raw, 0)

func shake128*(input: openArray[byte], outLen: int): seq[byte] =
  doAssert outLen >= 0
  result = newSeq[byte](outLen)
  var st = initShake128()
  if input.len > 0:
    st.absorb(input)
  st.finalizeAbsorb()
  if outLen > 0:
    st.squeeze(result)

func shake128String*(s: string, outLen: int): seq[byte] =
  if s.len == 0:
    let empty: array[0, byte] = []
    return shake128(empty, outLen)
  shake128(s.toOpenArrayByte(0, s.high), outLen)

func shake256Digest*(input: openArray[byte]): Digest256 =
  var st = initShake256()
  if input.len > 0:
    st.absorb(input)
  st.finalizeAbsorb()
  st.squeeze(result)

func shake256String*(s: string): Digest256 =
  if s.len == 0:
    let empty: array[0, byte] = []
    return shake256Digest(empty)
  shake256Digest(s.toOpenArrayByte(0, s.high))

# ---------------------------------------------------------------------------
# 5. Single-Gear `16,384`-Bit `LtHash1024` (`F_65537^1024`, Zero-Bias Division-Free)
# ---------------------------------------------------------------------------

const
  LtHashLanes* = 1024
  LtHashModulus* = 65537'u32
  LtHashSerializedBytes* = 2176 ## 2048B low-16-bits LE + 128B bit-16 overflow bitmap

type
  LtHash1024* = object
    lanes*: array[LtHashLanes, uint32] ## Every lane strictly in `0'u32 .. 65536'u32`

func reduceWord32Mod65537Exact*(w: uint32): uint32 {.inline.} =
  ## Exact zero-bias division-free reduction of `w in 0 .. 2^32 - 2` modulo `65537`:
  ## Since `(2^16 - 1)*(2^16 + 1) = 65535 * 65537 = 2^32 - 1 = 0xFFFFFFFF` and
  ## `2^16 === -1 (mod 65537)`, `w = lo + 2^16 * hi === lo - hi (mod 65537)`.
  ## Every residue `0..65536` occurs exactly `65,535` times across `0 .. 0xFFFFFFFE`.
  doAssert w != 0xFFFFFFFF'u32, "0xFFFFFFFF must be rejected before mod-65537 reduction"
  let lo = w and 0xFFFF'u32
  let hi = w shr 16
  if lo >= hi: (lo - hi) else: (LtHashModulus - (hi - lo))

func ltHashZero*(): LtHash1024 {.inline.} =
  discard

{.push checks: off.}
func ltHashExtractWord(acc: var LtHash1024, outLane: var int, w: uint32) {.inline.} =
  ## Zero-bias rejection sampling: `0xFFFFFFFF` is skipped, anything else fills the next lane.
  if w != 0xFFFFFFFF'u32 and outLane < LtHashLanes:
    let lo = w and 0xFFFF'u32
    let hi = w shr 16
    acc.lanes[outLane] = if lo >= hi: (lo - hi) else: (LtHashModulus - (hi - lo))
    inc outLane

func ltHashSqueezeState*(state: var array[25, uint64]): LtHash1024 =
  ## Squeezes `1,024` lanes from a `SHAKE128` state whose last padded block has been XORed in
  ## but not yet permuted (`rate = 168 B = 21 x uint64 = 42 x uint32 LE`).
  var outLane = 0
  while outLane < LtHashLanes:
    keccakF1600(state)
    for k in 0 ..< 21:
      let w64 = state[k]
      ltHashExtractWord(result, outLane, uint32(w64 and 0xFFFFFFFF'u64))
      ltHashExtractWord(result, outLane, uint32(w64 shr 32))

func ltHashSqueezeStates4(a: var Keccak4State, outs: var array[4, LtHash1024]) =
  ## Each lane keeps its own output position, so a rejected word in one lane only makes that
  ## lane take longer; the others ignore the extra permutations.
  var outLane: array[4, int]
  while outLane[0] < LtHashLanes or outLane[1] < LtHashLanes or
        outLane[2] < LtHashLanes or outLane[3] < LtHashLanes:
    keccakF1600x4Interleaved(a)
    for l in 0 ..< 4:
      for k in 0 ..< 21:
        let w64 = a[k][l]
        ltHashExtractWord(outs[l], outLane[l], uint32(w64 and 0xFFFFFFFF'u64))
        ltHashExtractWord(outs[l], outLane[l], uint32(w64 shr 32))

func ltHashSqueezeState4*(states: array[4, array[25, uint64]], outs: var array[4, LtHash1024]) =
  ## `ltHashSqueezeState` on four states at once.
  var a: Keccak4State
  for i in 0 ..< 25:
    for l in 0 ..< 4:
      a[i][l] = states[l][i]
  ltHashSqueezeStates4(a, outs)
{.pop.}

func padShake128ForLtHash(st: var ShakeXofState) =
  ## `SHAKE128` padding XORed into the state without the final permutation.
  doAssert st.rate == Shake128RateBytes and (not st.squeezing)
  for i in st.pos ..< Shake128RateBytes:
    st.buf[i] = 0'u8
  st.buf[st.pos] = st.buf[st.pos] xor 0x1F'u8
  st.buf[Shake128RateBytes - 1] = st.buf[Shake128RateBytes - 1] xor 0x80'u8
  xorRateBlock(st.state, st.buf, 0, Shake128RateBytes)
  st.squeezing = true

func absorbLtHashLeaf(sha1Namespace: bool, mode, canonicalPath: string,
                      blobOid: Digest256): ShakeXofState =
  doAssert '\0' notin mode and '\0' notin canonicalPath, "NUL byte forbidden in LtHash1024 leaf fields"
  result = initShake128()
  result.absorbString("rocaos:lthash:v2:L:")
  result.absorbByte(if sha1Namespace: 1'u8 else: 0'u8)
  result.absorbString(mode)
  result.absorbByte(0'u8)
  result.absorbString(canonicalPath)
  result.absorbByte(0'u8)
  if sha1Namespace:
    result.absorb(blobOid.toOpenArray(0, 19))
  else:
    result.absorb(blobOid)
  padShake128ForLtHash(result)

func absorbLtHashMount(sha1Namespace: bool, canonicalPrefix: string,
                       childStepId: Digest256): ShakeXofState =
  doAssert '\0' notin canonicalPrefix, "NUL byte forbidden in LtHash1024 mount prefix"
  result = initShake128()
  result.absorbString("rocaos:lthash:v2:M:")
  result.absorbByte(if sha1Namespace: 1'u8 else: 0'u8)
  result.absorbString(canonicalPrefix)
  result.absorbByte(0'u8)
  result.absorb(childStepId)
  padShake128ForLtHash(result)

func ltHashForLeaf*(sha1Namespace: bool, mode: string,
                    canonicalPath: string, blobOid: Digest256): LtHash1024 =
  var st = absorbLtHashLeaf(sha1Namespace, mode, canonicalPath, blobOid)
  ltHashSqueezeState(st.state)

func ltHashForMount*(sha1Namespace: bool, canonicalPrefix: string,
                     childStepId: Digest256): LtHash1024 =
  var st = absorbLtHashMount(sha1Namespace, canonicalPrefix, childStepId)
  ltHashSqueezeState(st.state)

type
  LtHashBatchItem* = object
    isMount*: bool
    sha1Namespace*: bool
    mode*: string     ## Leaf mode; ignored for a mount
    path*: string     ## Canonical leaf path or mount prefix
    target*: Digest256 ## Blob / gitlink OID, or the mounted child's stepId

func ltHash1024Batch4*(items: array[4, LtHashBatchItem], outs: var array[4, LtHash1024]) =
  ## `ltHashForLeaf` / `ltHashForMount` for four entries, squeezing with the 4-way permutation.
  ## (Absorbing stays scalar: almost every entry fits in one 168-byte block.)
  var a: Keccak4State
  for l in 0 ..< 4:
    let st =
      if items[l].isMount:
        absorbLtHashMount(items[l].sha1Namespace, items[l].path, items[l].target)
      else:
        absorbLtHashLeaf(items[l].sha1Namespace, items[l].mode, items[l].path, items[l].target)
    for i in 0 ..< 25:
      a[i][l] = st.state[i]
  ltHashSqueezeStates4(a, outs)

{.push checks: off.}
func ltHashAddInPlace*(acc: var LtHash1024, x: LtHash1024) {.inline.} =
  for i in 0 ..< LtHashLanes:
    let s = acc.lanes[i] + x.lanes[i]
    acc.lanes[i] = if s >= LtHashModulus: (s - LtHashModulus) else: s

func ltHashSubInPlace*(acc: var LtHash1024, x: LtHash1024) {.inline.} =
  for i in 0 ..< LtHashLanes:
    let a = acc.lanes[i]
    let b = x.lanes[i]
    acc.lanes[i] = if a >= b: (a - b) else: (LtHashModulus - (b - a))

func ltHashAdd*(a, b: LtHash1024): LtHash1024 {.inline.} =
  for i in 0 ..< LtHashLanes:
    let s = a.lanes[i] + b.lanes[i]
    result.lanes[i] = if s >= LtHashModulus: (s - LtHashModulus) else: s

func ltHashSub*(a, b: LtHash1024): LtHash1024 {.inline.} =
  for i in 0 ..< LtHashLanes:
    let x = a.lanes[i]
    let y = b.lanes[i]
    result.lanes[i] = if x >= y: (x - y) else: (LtHashModulus - (y - x))
{.pop.}

func ltHashMerge3Way*(base, branchA, branchB: LtHash1024): LtHash1024 {.inline.} =
  ## Disjoint 3-way homomorphic merge in `F_65537^1024`: `A + (B - base) (mod 65537)`.
  ltHashAdd(branchA, ltHashSub(branchB, base))

func serializeLtHash1024*(h: LtHash1024): array[LtHashSerializedBytes, byte] =
  for i in 0 ..< LtHashLanes:
    let v = h.lanes[i]
    doAssert v < LtHashModulus
    let lo16 = uint16(v and 0xFFFF'u32)
    result[2 * i]     = byte(lo16 and 0xFF'u16)
    result[2 * i + 1] = byte((lo16 shr 8) and 0xFF'u16)
    if v == 65536'u32:
      let bIdx = 2048 + (i shr 3)
      result[bIdx] = result[bIdx] or byte(1'u8 shl uint8(i and 7))

func deserializeLtHash1024*(src: openArray[byte], outH: var LtHash1024): bool =
  if src.len != LtHashSerializedBytes:
    return false
  var tmp: LtHash1024
  for i in 0 ..< LtHashLanes:
    let lo16 = uint16(src[2 * i]) or (uint16(src[2 * i + 1]) shl 8)
    let bit16 = (src[2048 + (i shr 3)] shr uint8(i and 7)) and 1'u8
    if bit16 != 0'u8:
      if lo16 != 0'u16:
        return false ## Illegal residue > 65536 -> corruption refusal!
      tmp.lanes[i] = 65536'u32
    else:
      tmp.lanes[i] = uint32(lo16)
  outH = tmp
  true

func ltHashStepId*(h: LtHash1024): Digest256 =
  const dom = "rocaos:lthash:step:v2:"
  var buf: array[dom.len + LtHashSerializedBytes, byte]
  for i in 0 ..< dom.len:
    buf[i] = byte(ord(dom[i]))
  let ser = serializeLtHash1024(h)
  for i in 0 ..< LtHashSerializedBytes:
    buf[dom.len + i] = ser[i]
  sha256Digest(buf)

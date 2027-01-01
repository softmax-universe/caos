## RFC 1950 (zlib) / RFC 1951 (Deflate) codec in pure Nim, so `librocaos.a` keeps linking with
## `-lm` only. `zlibCompress` emits one final block (fixed or dynamic Huffman, whichever is
## smaller); `zlibDecompress` accepts any conforming stream and checks Adler-32.

import ./rocaos_git_delta

const
  WindowSize = 32768
  MinMatch = 3
  MaxMatch = 258
  HashBits = 15
  MaxChain = 96
  MaxCodeBits = 15

  LenBase: array[29, int] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51,
                             59, 67, 83, 99, 115, 131, 163, 195, 227, 258]
  LenExtra: array[29, int] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3,
                              4, 4, 4, 4, 5, 5, 5, 5, 0]
  DistBase: array[30, int] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257,
                              385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289,
                              16385, 24577]
  DistExtra: array[30, int] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8,
                               9, 9, 10, 10, 11, 11, 12, 12, 13, 13]
  ClOrder: array[19, int] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15]

type
  BitWriter = object
    buf: seq[byte]
    acc: uint32
    n: int

  Token = object
    dist: uint16 ## 0 => literal
    val: uint16  ## literal byte or match length

proc put(w: var BitWriter, value, bits: int) {.inline.} =
  w.acc = w.acc or (uint32(value) shl w.n)
  w.n += bits
  while w.n >= 8:
    w.buf.add(byte(w.acc and 0xFF'u32))
    w.acc = w.acc shr 8
    w.n -= 8

func reverseBits(code, len: int): int =
  for i in 0 ..< len:
    result = result or (((code shr i) and 1) shl (len - 1 - i))

func canonicalCodes(lens: openArray[int]): seq[int] =
  ## Bit-reversed canonical Huffman codes (Deflate emits codes MSB first into an LSB-first stream).
  var count: array[MaxCodeBits + 1, int]
  for l in lens: inc count[l]
  count[0] = 0
  var next: array[MaxCodeBits + 1, int]
  var code = 0
  for bits in 1 .. MaxCodeBits:
    code = (code + count[bits - 1]) shl 1
    next[bits] = code
  result = newSeq[int](lens.len)
  for i, l in lens:
    if l > 0:
      result[i] = reverseBits(next[l], l)
      inc next[l]

func huffmanLengths(freqs: openArray[int], maxBits: int): seq[int] =
  ## Huffman code lengths limited to `maxBits` (frequencies are halved until the tree fits).
  result = newSeq[int](freqs.len)
  var f = @freqs
  var used = 0
  for x in f:
    if x > 0: inc used
  # A code needs two symbols to be complete.
  var i = 0
  while used < 2:
    if f[i] == 0:
      f[i] = 1
      inc used
    inc i
  while true:
    var weight: seq[int]
    var parent: seq[int]
    var heap: seq[int] ## node ids, binary min-heap by weight
    var leafSym: seq[int]
    proc less(a, b: int): bool = weight[a] < weight[b] or (weight[a] == weight[b] and a < b)
    template push(node: int) =
      heap.add(node)
      var c = heap.high
      while c > 0 and less(heap[c], heap[(c - 1) div 2]):
        swap(heap[c], heap[(c - 1) div 2])
        c = (c - 1) div 2
    proc pop(): int =
      result = heap[0]
      let last = heap.pop()
      if heap.len > 0:
        heap[0] = last
        var p = 0
        while true:
          var m = p
          if 2 * p + 1 < heap.len and less(heap[2 * p + 1], heap[m]): m = 2 * p + 1
          if 2 * p + 2 < heap.len and less(heap[2 * p + 2], heap[m]): m = 2 * p + 2
          if m == p: break
          swap(heap[p], heap[m])
          p = m
    for sym, x in f:
      if x > 0:
        weight.add(x)
        parent.add(-1)
        leafSym.add(sym)
        push(weight.high)
    while heap.len > 1:
      let a = pop()
      let b = pop()
      weight.add(weight[a] + weight[b])
      parent.add(-1)
      parent[a] = weight.high
      parent[b] = weight.high
      push(weight.high)
    var fits = true
    for leaf, sym in leafSym:
      var depth = 0
      var node = leaf
      while parent[node] >= 0:
        node = parent[node]
        inc depth
      result[sym] = depth
      if depth > maxBits: fits = false
    if fits: return
    for x in f.mitems:
      if x > 0: x = (x + 1) shr 1

func lenSymbol(length: int): int =
  result = 28
  while LenBase[result] > length: dec result

func distSymbol(dist: int): int =
  result = 29
  while DistBase[result] > dist: dec result

proc tokenize(data: openArray[byte]): seq[Token] =
  ## LZ77 with hash chains and one-step lazy matching.
  result = newSeqOfCap[Token](data.len div 3 + 16)
  var head = newSeq[int32](1 shl HashBits)
  for h in head.mitems: h = -1
  var prev = newSeq[int32](min(max(data.len, 1), WindowSize))
  let n = data.len

  template hashAt(p: int): int =
    int(((uint32(data[p]) shl 10) xor (uint32(data[p + 1]) shl 5) xor uint32(data[p + 2])) and
        uint32((1 shl HashBits) - 1))

  proc insert(p: int, data: openArray[byte]) =
    if p + MinMatch <= n:
      let h = hashAt(p)
      prev[p mod prev.len] = head[h]
      head[h] = int32(p)

  proc longest(p: int, data: openArray[byte]): tuple[len, dist: int] =
    if p + MinMatch > n: return
    var cand = int(head[hashAt(p)])
    var probes = 0
    let limit = min(MaxMatch, n - p)
    while cand >= 0 and p - cand <= WindowSize and probes < MaxChain:
      inc probes
      var l = 0
      while l < limit and data[cand + l] == data[p + l]: inc l
      if l > result.len:
        result = (l, p - cand)
        if l == limit: break
      let older = int(prev[cand mod prev.len])
      if older >= cand: break
      cand = older
    if result.len < MinMatch or (result.len == MinMatch and result.dist > 4096):
      result = (0, 0)

  var pos = 0
  while pos < n:
    var m = longest(pos, data)
    insert(pos, data)
    if m.len == 0:
      result.add(Token(dist: 0, val: uint16(data[pos])))
      inc pos
      continue
    while m.len < MaxMatch and pos + 1 < n:
      let nxt = longest(pos + 1, data)
      if nxt.len <= m.len: break
      result.add(Token(dist: 0, val: uint16(data[pos])))
      inc pos
      insert(pos, data)
      m = nxt
    result.add(Token(dist: uint16(m.dist), val: uint16(m.len)))
    for p in pos + 1 ..< pos + m.len:
      insert(p, data)
    pos += m.len

func fixedLitLens(): seq[int] =
  result = newSeq[int](288)
  for i in 0 ..< 288:
    result[i] = if i < 144: 8 elif i < 256: 9 elif i < 280: 7 else: 8

func fixedDistLens(): seq[int] =
  result = newSeq[int](30)
  for i in 0 ..< 30: result[i] = 5

proc emitTokens(w: var BitWriter, tokens: seq[Token], litLens, distLens: seq[int]) =
  let litCodes = canonicalCodes(litLens)
  let distCodes = canonicalCodes(distLens)
  for t in tokens:
    if t.dist == 0:
      w.put(litCodes[int(t.val)], litLens[int(t.val)])
    else:
      let ls = lenSymbol(int(t.val))
      w.put(litCodes[257 + ls], litLens[257 + ls])
      w.put(int(t.val) - LenBase[ls], LenExtra[ls])
      let ds = distSymbol(int(t.dist))
      w.put(distCodes[ds], distLens[ds])
      w.put(int(t.dist) - DistBase[ds], DistExtra[ds])
  w.put(litCodes[256], litLens[256])

proc zlibCompress*(raw: openArray[byte]): seq[byte] =
  let tokens = tokenize(raw)
  var litFreq = newSeq[int](286)
  var distFreq = newSeq[int](30)
  litFreq[256] = 1
  for t in tokens:
    if t.dist == 0:
      inc litFreq[int(t.val)]
    else:
      inc litFreq[257 + lenSymbol(int(t.val))]
      inc distFreq[distSymbol(int(t.dist))]
  let dynLit = huffmanLengths(litFreq, MaxCodeBits)
  let dynDist = huffmanLengths(distFreq, MaxCodeBits)
  var hlit = 286
  while hlit > 257 and dynLit[hlit - 1] == 0: dec hlit
  var hdist = 30
  while hdist > 1 and dynDist[hdist - 1] == 0: dec hdist

  # Run-length encode the code lengths (RFC 1951 section 3.2.7).
  var all = dynLit[0 ..< hlit]
  all.add(dynDist[0 ..< hdist])
  var rle: seq[tuple[sym, extra, bits: int]]
  var i = 0
  while i < all.len:
    var run = 1
    while i + run < all.len and all[i + run] == all[i]: inc run
    let v = all[i]
    i += run
    if v == 0:
      while run >= 11:
        let k = min(run, 138)
        rle.add((18, k - 11, 7))
        run -= k
      if run >= 3:
        rle.add((17, run - 3, 3))
        run = 0
    else:
      rle.add((v, 0, 0))
      dec run
      while run >= 3:
        let k = min(run, 6)
        rle.add((16, k - 3, 2))
        run -= k
    for _ in 0 ..< run: rle.add((v, 0, 0))
  var clFreq = newSeq[int](19)
  for r in rle: inc clFreq[r.sym]
  let clLens = huffmanLengths(clFreq, 7)
  var hclen = 19
  while hclen > 4 and clLens[ClOrder[hclen - 1]] == 0: dec hclen

  let fixLit = fixedLitLens()
  let fixDist = fixedDistLens()
  var dynBits = 14 + 3 * hclen
  for r in rle: dynBits += clLens[r.sym] + r.bits
  var fixBits = 0
  for s in 0 ..< 286:
    dynBits += litFreq[s] * dynLit[s]
    fixBits += litFreq[s] * fixLit[s]
  for s in 0 ..< 30:
    dynBits += distFreq[s] * dynDist[s]
    fixBits += distFreq[s] * fixDist[s]

  var w = BitWriter(buf: newSeqOfCap[byte](raw.len div 2 + 64))
  w.buf.add(0x78'u8)
  w.buf.add(0x9C'u8)
  w.put(1, 1) ## BFINAL
  if fixBits <= dynBits:
    w.put(1, 2)
    w.emitTokens(tokens, fixLit, fixDist)
  else:
    w.put(2, 2)
    w.put(hlit - 257, 5)
    w.put(hdist - 1, 5)
    w.put(hclen - 4, 4)
    for k in 0 ..< hclen: w.put(clLens[ClOrder[k]], 3)
    let clCodes = canonicalCodes(clLens)
    for r in rle:
      w.put(clCodes[r.sym], clLens[r.sym])
      w.put(r.extra, r.bits)
    w.emitTokens(tokens, dynLit[0 ..< hlit], dynDist[0 ..< hdist])
  if w.n > 0: w.put(0, 8 - w.n)
  let ad = adler32Checksum(raw)
  for shift in [24, 16, 8, 0]:
    w.buf.add(byte((ad shr shift) and 0xFF'u32))
  w.buf

# ---------------------------------------------------------------------------
# Inflate
# ---------------------------------------------------------------------------

type
  BitReader = object
    pos: int
    acc: uint32
    n: int

  Huffman = object
    count: array[MaxCodeBits + 1, int]
    symbols: seq[int]

proc get(r: var BitReader, src: openArray[byte], bits: int, ok: var bool): int =
  while r.n < bits:
    if r.pos >= src.len:
      ok = false
      return 0
    r.acc = r.acc or (uint32(src[r.pos]) shl r.n)
    inc r.pos
    r.n += 8
  result = int(r.acc and ((1'u32 shl bits) - 1'u32))
  r.acc = r.acc shr bits
  r.n -= bits

func initHuffman(lens: openArray[int], ok: var bool): Huffman =
  for l in lens: inc result.count[l]
  result.count[0] = 0
  var left = 1
  for bits in 1 .. MaxCodeBits:
    left = left shl 1
    left -= result.count[bits]
    if left < 0:
      ok = false ## over-subscribed code
      return
  var offs: array[MaxCodeBits + 2, int]
  for bits in 1 .. MaxCodeBits:
    offs[bits + 1] = offs[bits] + result.count[bits]
  result.symbols = newSeq[int](lens.len)
  for sym, l in lens:
    if l > 0:
      result.symbols[offs[l]] = sym
      inc offs[l]

proc decode(r: var BitReader, src: openArray[byte], h: Huffman, ok: var bool): int =
  var code, first, index = 0
  for bits in 1 .. MaxCodeBits:
    code = code or r.get(src, 1, ok)
    if not ok: return 0
    let count = h.count[bits]
    if code - first < count:
      return h.symbols[index + code - first]
    index += count
    first = (first + count) shl 1
    code = code shl 1
  ok = false

proc zlibDecompressPrefix*(src: openArray[byte], maxLen: int, outBytes: var seq[byte],
                           consumed: var int): bool =
  ## Inflates the one zlib stream at the start of `src` and sets `consumed` to its length. `false`
  ## on a malformed or truncated stream, an Adler-32 mismatch, or output longer than `maxLen`.
  consumed = 0
  outBytes = @[]
  if maxLen < 0 or src.len < 6 or (src[0] shr 4) > 7 or (src[0] and 0x0F'u8) != 8'u8 or (src[1] and 0x20'u8) != 0'u8 or
     (int(src[0]) * 256 + int(src[1])) mod 31 != 0:
    return false
  var r = BitReader(pos: 2)
  var ok = true
  var final = false
  while not final:
    final = r.get(src, 1, ok) == 1
    let kind = r.get(src, 2, ok)
    if not ok or kind == 3: return false
    if kind == 0:
      r.acc = 0
      r.n = 0
      if r.pos + 4 > src.len: return false
      let n = int(src[r.pos]) or (int(src[r.pos + 1]) shl 8)
      let nn = int(src[r.pos + 2]) or (int(src[r.pos + 3]) shl 8)
      r.pos += 4
      if (n xor 0xFFFF) != nn or r.pos + n > src.len or n > maxLen - outBytes.len: return false
      for k in 0 ..< n: outBytes.add(src[r.pos + k])
      r.pos += n
      continue
    var litLens, distLens: seq[int]
    if kind == 1:
      litLens = fixedLitLens()
      distLens = fixedDistLens()
    else:
      let hlit = r.get(src, 5, ok) + 257
      let hdist = r.get(src, 5, ok) + 1
      let hclen = r.get(src, 4, ok) + 4
      if not ok or hlit > 286 or hdist > 32: return false
      var clLens = newSeq[int](19)
      for k in 0 ..< hclen: clLens[ClOrder[k]] = r.get(src, 3, ok)
      let cl = initHuffman(clLens, ok)
      if not ok: return false
      var lens: seq[int]
      while lens.len < hlit + hdist:
        let s = r.decode(src, cl, ok)
        if not ok: return false
        var v = s
        var rep = 1
        if s == 16:
          if lens.len == 0: return false
          v = lens[^1]
          rep = 3 + r.get(src, 2, ok)
        elif s == 17:
          v = 0
          rep = 3 + r.get(src, 3, ok)
        elif s == 18:
          v = 0
          rep = 11 + r.get(src, 7, ok)
        if not ok or lens.len + rep > hlit + hdist: return false
        for _ in 0 ..< rep: lens.add(v)
      litLens = lens[0 ..< hlit]
      distLens = lens[hlit ..< lens.len]
    if litLens[256] == 0: return false
    let lit = initHuffman(litLens, ok)
    let dst = initHuffman(distLens, ok)
    if not ok: return false
    while true:
      let s = r.decode(src, lit, ok)
      if not ok: return false
      if s == 256: break
      if s < 256:
        if outBytes.len >= maxLen: return false
        outBytes.add(byte(s))
      else:
        let li = s - 257
        if li >= LenBase.len: return false
        let length = LenBase[li] + r.get(src, LenExtra[li], ok)
        let di = r.decode(src, dst, ok)
        if not ok or di >= DistBase.len: return false
        let dist = DistBase[di] + r.get(src, DistExtra[di], ok)
        if not ok or dist > outBytes.len or length > maxLen - outBytes.len: return false
        let start = outBytes.len - dist
        for k in 0 ..< length:
          let b = outBytes[start + k]
          outBytes.add(b)
  if r.pos + 4 > src.len: return false
  consumed = r.pos + 4
  var want = 0'u32
  for k in 0 ..< 4: want = (want shl 8) or uint32(src[r.pos + k])
  want == adler32Checksum(outBytes)

proc zlibDecompress*(src: openArray[byte], maxLen: int, outBytes: var seq[byte]): bool =
  ## `zlibDecompressPrefix` for a buffer that holds exactly one stream (no trailing bytes).
  var consumed = 0
  zlibDecompressPrefix(src, maxLen, outBytes, consumed) and consumed == src.len

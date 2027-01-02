import std/[random]
import ../src/[rocaos_deflate, rocaos_git_delta]

# Fixed- and dynamic-Huffman, stored, multi-block and independently generated zlib streams.
# Python zlib fixtures below are ordinary test strings, not the encoder under test.
proc hexBytes(s: string): seq[byte] =
  for i in countup(0, s.high, 2):
    var v = 0
    for k in i .. i + 1:
      v = v * 16 + (if s[k] <= '9': ord(s[k]) - ord('0') else: ord(s[k]) - ord('a') + 10)
    result.add(byte(v))

var rng = initRand(12345)
for i in 0 .. 120:
  let n = if i < 30: i else: rng.rand(1..70000)
  var raw = newSeq[byte](n)
  for b in raw.mitems: b = byte(rng.rand(0..(if i mod 3 == 0: 255 else: 5)))
  let packed = zlibCompress(raw)
  var plain: seq[byte]
  doAssert zlibDecompress(packed, n, plain) and plain == raw
  if n > 0: doAssert not zlibDecompress(packed, n-1, plain)
  doAssert zlibDecompress(zlibWrapStored(raw), n, plain) and plain == raw
  for cut in [0, 1, 2, 3, 4, packed.len - 1]:
    doAssert not zlibDecompress(packed[0 ..< cut], n, plain)
  var bad = packed
  bad[^1] = bad[^1] xor 1
  doAssert not zlibDecompress(bad, n, plain)
  bad = packed
  bad.add(0)
  doAssert not zlibDecompress(bad, n, plain)

# A long repeated run crosses the 32-KiB LZ77 window many times.
var raw = newSeq[byte](200000)
for i in 0 ..< raw.len: raw[i] = byte((i div 1000) mod 4)
let packed = zlibCompress(raw)
var plain: seq[byte]
doAssert packed.len < 2000
doAssert zlibDecompress(packed, raw.len, plain) and plain == raw
doAssert not zlibDecompress(packed, -1, plain)

# Interoperability fixtures inserted below.
block:
  let z = hexBytes("789ccb48cdc9c9570872735630b43435d00712865c195416030027511924")
  var decoded: seq[byte]
  doAssert zlibDecompress(z, 100, decoded)
  doAssert adler32Checksum(decoded) == 659626276'u32
block:
  let z = hexBytes("789c6360646266616563e7e0e4e2e6e1e5e3171014121611151397909492969195935750545256515553d7d0d4d2d6d1d5d33730343236313533b7b0b4b2b6b1b5b37770747276717573f7f0f4f2f6f1f5f30f080c0a0e090d0b8f888c8a8e898d8b4f484c4a4e494d4bcfc8cccacec9cdcb2f282c2a2e292d2bafa8acaaaea9adab6f686c6a6e696d6befe8eceaeee9edeb9f3071d2e42953a74d9f3173d6ec3973e7cd5fb070d1e2254b972d5fb172d5ea356bd7addfb071d3e62d5bb76ddfb173d7ee3d7bf7ed3f70f0d0e123478f1d3f71f2d4e93367cf9dbf70f1d2e52b57af5dbf71f3d6ed3b77efdd7ff0f0d1e3274f9f3d7ff1f2d5eb376fdfbdfff0f1d3e72f5fbf7dfff1f3d7ef3f7ffffd6718f5ffa8ff47fd3feaff51ff8ffa7fd4ffa3fe1ff5ffa8ff47fd3feaff51ff8ffa7fd4ffa3fe1ff5ffa8ff47fd3feaff51ff8ffa7fd4ffa3fe1ff5ffa8ff47fd3feaff51ff8ffa7fd4ffa3fe1ff5ffa8ff47fd3feaff51ff8ffa7f08fa1f00f475ed1e")
  var decoded: seq[byte]
  doAssert zlibDecompress(z, 10240, decoded)
  doAssert adler32Checksum(decoded) == 4101369118'u32
block:
  let z = hexBytes("789cedc3010d0030080020abeadfbf82f650d88800b6cb7a5f5555555555555555555555555555559b7306fb02ffc4")
  var decoded: seq[byte]
  doAssert zlibDecompress(z, 17500, decoded)
  doAssert adler32Checksum(decoded) == 4211277764'u32

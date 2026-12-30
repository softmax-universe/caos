## Standard Git Pack-Delta (`gitformat-pack(5)`) Rolling-Window Encoder, Patcher & Pack v2 Streamer
## (Nim 2.2.6, Zero External Dependencies — Bit-for-Bit Interoperable with `/usr/bin/git`).
##
## Implements Git's battle-tested `diff-delta.c` / `patch-delta.c` & Pack v2 format:
##   1. `createGitDelta(base, target)`:
##      - Base-128 little-endian `source_size` and `target_size` varint headers.
##      - 16-byte sliding Rabin/polynomial rolling-window hash index over `base` (with bounded
##        hash chains and backward/forward match extension across uncommitted literal bytes).
##      - Authentic Git delta opcodes:
##        * `COPY` (`0x80 | off_mask | size_mask`, 0..4 LE offset bytes, 0..3 LE size bytes,
##          including Git's `size == 0 => 0x10000` rule).
##        * `INSERT` (`0x01..0x7F`, 1..127 literal bytes; `0x00` strictly reserved/rejected).
##   2. `applyGitDelta(base, delta, outTarget)`:
##      - Exact `patch-delta.c` decoder & verifier rejecting truncated, overlong, out-of-bounds,
##        or reserved-opcode (`0x00`) delta streams.
##   3. `buildGitPackV2Sha256(entries)`:
##      - Emits genuine `PACK` v2 (`OBJ_COMMIT=1`, `OBJ_TREE=2`, `OBJ_BLOB=3`, `OBJ_OFS_DELTA=6`,
##        `OBJ_REF_DELTA=7`) with RFC 1950 zlib framing (Adler-32 mod 65521) and 32-byte SHA-256
##        pack trailer, verifiable directly by `git index-pack --strict` / `git unpack-objects`.

import ./rocaos_crypto

const
  GitDeltaWindow* = 16
  GitMaxChainProbes = 64
  GitMaxCopySpan = (1 shl 24) - 1 ## Max bytes per single Git COPY instruction (< 16 MiB)
  DefaultMaxGitDeltaTargetBytes* = 64 * 1024 * 1024 ## 64 MiB default OOM-bomb guard in applyGitDelta

  GitObjCommit*   = 1'u8
  GitObjTree*     = 2'u8
  GitObjBlob*     = 3'u8
  GitObjTag*      = 4'u8
  GitObjOfsDelta* = 6'u8
  GitObjRefDelta* = 7'u8

type
  GitPackInputKind* = enum
    gpikRawObject
    gpikOfsDelta
    gpikRefDelta

  GitPackInputEntry* = object
    case kind*: GitPackInputKind
    of gpikRawObject:
      objType*: uint8 ## GitObjBlob (3), GitObjTree (2), GitObjCommit (1)
      rawBody*: seq[byte]
    of gpikOfsDelta:
      baseEntryIndex*: int ## Must satisfy 0 <= baseEntryIndex < current entry index
      ofsDeltaBytes*: seq[byte]
    of gpikRefDelta:
      baseOid*: Digest256
      refDeltaBytes*: seq[byte]

# ---------------------------------------------------------------------------
# 1. Git Delta Size Varints & COPY / INSERT Opcode Emitters (`diff-delta.c`)
# ---------------------------------------------------------------------------

func appendGitDeltaSizeVarint*(dst: var seq[byte], sizeVal: int) {.inline.} =
  doAssert sizeVal >= 0
  var v = uint64(sizeVal)
  var b = byte(v and 0x7F'u64)
  v = v shr 7
  while v > 0'u64:
    dst.add(b or 0x80'u8)
    b = byte(v and 0x7F'u64)
    v = v shr 7
  dst.add(b)

func readGitDeltaSizeVarint*(src: openArray[byte], pos: var int, outVal: var int): bool {.inline.} =
  var shift = 0
  var acc = 0'u64
  while true:
    if pos >= src.len or shift > 56:
      return false
    let b = src[pos]
    inc pos
    acc = acc or (uint64(b and 0x7F'u8) shl uint64(shift))
    if (b and 0x80'u8) == 0'u8:
      break
    shift += 7
  if acc > uint64(high(int)):
    return false
  outVal = int(acc)
  true

func emitGitInsert*(dst: var seq[byte], lit: openArray[byte]) =
  var off = 0
  while off < lit.len:
    let chunk = min(127, lit.len - off)
    dst.add(byte(chunk)) ## 0x01 .. 0x7F
    for i in 0 ..< chunk:
      dst.add(lit[off + i])
    off += chunk

func emitGitCopySingle(dst: var seq[byte], copyOff: int, copyLen: int) {.inline.} =
  doAssert copyOff >= 0 and uint64(copyOff) <= 0xFFFFFFFF'u64 and
           copyLen >= 1 and copyLen <= GitMaxCopySpan
  var cmd = 0x80'u8
  var params: array[7, byte]
  var nParams = 0

  let uOff = uint32(copyOff)
  if (uOff and 0x000000FF'u32) != 0'u32:
    cmd = cmd or 0x01'u8; params[nParams] = byte(uOff and 0xFF'u32); inc nParams
  if (uOff and 0x0000FF00'u32) != 0'u32:
    cmd = cmd or 0x02'u8; params[nParams] = byte((uOff shr 8) and 0xFF'u32); inc nParams
  if (uOff and 0x00FF0000'u32) != 0'u32:
    cmd = cmd or 0x04'u8; params[nParams] = byte((uOff shr 16) and 0xFF'u32); inc nParams
  if (uOff and 0xFF000000'u32) != 0'u32:
    cmd = cmd or 0x08'u8; params[nParams] = byte((uOff shr 24) and 0xFF'u32); inc nParams

  # In Git's patch-delta.c, omitting all size bytes encodes `copyLen == 0x10000` (65,536)!
  if copyLen != 0x10000:
    let uLen = uint32(copyLen)
    if (uLen and 0x0000FF'u32) != 0'u32:
      cmd = cmd or 0x10'u8; params[nParams] = byte(uLen and 0xFF'u32); inc nParams
    if (uLen and 0x00FF00'u32) != 0'u32:
      cmd = cmd or 0x20'u8; params[nParams] = byte((uLen shr 8) and 0xFF'u32); inc nParams
    if (uLen and 0xFF0000'u32) != 0'u32:
      cmd = cmd or 0x40'u8; params[nParams] = byte((uLen shr 16) and 0xFF'u32); inc nParams

  dst.add(cmd)
  for i in 0 ..< nParams:
    dst.add(params[i])

func emitGitCopy*(dst: var seq[byte], copyOff: int, copyLen: int) =
  var curOff = copyOff
  var rem = copyLen
  while rem > 0:
    let step = min(rem, 0x10000) ## Prefer Git's 1-byte compact 64 KiB steps on huge spans
    emitGitCopySingle(dst, curOff, step)
    curOff += step
    rem -= step

# ---------------------------------------------------------------------------
# 2. Rolling 16-Byte Window Git Delta Encoder (`createGitDelta`)
# ---------------------------------------------------------------------------

const
  RollMul = 257'u64
  # RollMul^(GitDeltaWindow - 1) mod 2^64 = 257^15 mod 2^64:
  RollTopPow = block:
    var p = 1'u64
    for _ in 0 ..< (GitDeltaWindow - 1):
      p = p * RollMul
    p

func hashWindow16(buf: openArray[byte], start: int): uint64 {.inline.} =
  var h = 0'u64
  for i in 0 ..< GitDeltaWindow:
    h = h * RollMul + uint64(buf[start + i])
  h

func rollWindow16(prevHash: uint64, outByte, inByte: byte): uint64 {.inline.} =
  (prevHash - uint64(outByte) * RollTopPow) * RollMul + uint64(inByte)

func nextPow2(n: int): int {.inline.} =
  result = 16
  while result < n:
    result = result shl 1

func createGitDelta*(base, target: openArray[byte]): seq[byte] =
  ## Generates standard `gitformat-pack(5)` delta bytecode transforming `base` -> `target`.
  result = newSeqOfCap[byte](min(target.len + 32, 256))
  result.appendGitDeltaSizeVarint(base.len)
  result.appendGitDeltaSizeVarint(target.len)

  if target.len == 0:
    return

  if base.len < GitDeltaWindow or target.len < 4:
    result.emitGitInsert(target)
    return

  # Git COPY offsets are 32-bit unsigned (0 .. 0xFFFFFFFF); clamp indexable base span on 64-bit hosts
  let indexedBaseLen =
    when sizeof(int) > 4:
      min(base.len, int(0x1_0000_0000'i64))
    else:
      base.len

  # Fast-path shared prefix so common top-of-file headers emit 1 compact COPY immediately
  var prefixLen = 0
  let maxPref = min(indexedBaseLen, target.len)
  while prefixLen < maxPref and base[prefixLen] == target[prefixLen]:
    inc prefixLen

  var tPos = 0
  if prefixLen >= 4:
    result.emitGitCopy(0, prefixLen)
    tPos = prefixLen
    if tPos == target.len:
      return

  # Build 16-byte block index over `base` (`diff-delta.c` stride = 16)
  let numBlocks = indexedBaseLen div GitDeltaWindow
  let bucketCount = nextPow2(numBlocks * 2)
  let bucketMask = uint64(bucketCount - 1)
  var heads = newSeq[int32](bucketCount)
  for i in 0 ..< bucketCount: heads[i] = -1'i32
  var prev = newSeq[int32](numBlocks)

  for blk in 0 ..< numBlocks:
    let bOff = blk * GitDeltaWindow
    let h = hashWindow16(base, bOff)
    let slot = int((h xor (h shr 17) xor (h shr 33)) and bucketMask)
    prev[blk] = heads[slot]
    heads[slot] = int32(blk)

  var litStart = tPos
  if target.len - tPos < GitDeltaWindow:
    result.emitGitInsert(target.toOpenArray(litStart, target.high))
    return

  var winHash = hashWindow16(target, tPos)
  var haveWinHash = true

  while tPos <= target.len - GitDeltaWindow:
    if not haveWinHash:
      winHash = hashWindow16(target, tPos)
      haveWinHash = true

    let slot = int((winHash xor (winHash shr 17) xor (winHash shr 33)) and bucketMask)
    var blk = int(heads[slot])
    var bestBaseStart = -1
    var bestTargetStart = -1
    var bestLen = 0
    var probes = 0

    while blk >= 0 and probes < GitMaxChainProbes:
      inc probes
      let bOff = blk * GitDeltaWindow
      # Quick 4-corner byte filter before full match extension
      if base[bOff] == target[tPos] and
         base[bOff + 15] == target[tPos + 15] and
         base[bOff + 7] == target[tPos + 7]:
        var ok16 = true
        for k in 1 ..< 15:
          if base[bOff + k] != target[tPos + k]:
            ok16 = false
            break
        if ok16:
          # Extend backward into uncommitted literal bytes `[litStart ..< tPos]` (`diff-delta.c` trick!)
          var bStart = bOff
          var tStart = tPos
          while bStart > 0 and tStart > litStart and base[bStart - 1] == target[tStart - 1]:
            dec bStart
            dec tStart
          var mLen = (tPos - tStart) + GitDeltaWindow
          while bStart + mLen < indexedBaseLen and tStart + mLen < target.len and
                base[bStart + mLen] == target[tStart + mLen]:
            inc mLen
          if mLen > bestLen:
            bestLen = mLen
            bestBaseStart = bStart
            bestTargetStart = tStart
            if tStart + mLen == target.len:
              break
      blk = int(prev[blk])

    if bestLen >= GitDeltaWindow:
      if bestTargetStart > litStart:
        result.emitGitInsert(target.toOpenArray(litStart, bestTargetStart - 1))
      result.emitGitCopy(bestBaseStart, bestLen)
      tPos = bestTargetStart + bestLen
      litStart = tPos
      haveWinHash = false
    else:
      if tPos + GitDeltaWindow < target.len:
        winHash = rollWindow16(winHash, target[tPos], target[tPos + GitDeltaWindow])
      inc tPos

  if litStart < target.len:
    result.emitGitInsert(target.toOpenArray(litStart, target.high))

const
  SketchSlots* = 8

type
  DeltaSketch* = array[SketchSlots, uint32]

func deltaSketch*(data: openArray[byte]): DeltaSketch =
  ## Bottom-k sketch of the rolling 16-byte window hashes: similar contents share values.
  for slot in result.mitems: slot = high(uint32)
  if data.len < GitDeltaWindow:
    return
  var h = hashWindow16(data, 0)
  var i = 0
  while true:
    let v = uint32((h * 0x9E3779B97F4A7C15'u64) shr 32)
    if v < result[^1] and v notin result:
      var k = SketchSlots - 1
      while k > 0 and result[k - 1] > v:
        result[k] = result[k - 1]
        dec k
      result[k] = v
    if i + GitDeltaWindow >= data.len: break
    h = rollWindow16(h, data[i], data[i + GitDeltaWindow])
    inc i

func sketchOverlap*(a, b: DeltaSketch): int =
  for v in a:
    if v != high(uint32) and v in b: inc result

# ---------------------------------------------------------------------------
# 3. Exact Git Pack-Delta Decoder & Verifier (`patch-delta.c`)
# ---------------------------------------------------------------------------

func applyGitDelta*(base, delta: openArray[byte], outTarget: var seq[byte],
                    maxTargetBytes: int = DefaultMaxGitDeltaTargetBytes): bool =
  ## Applies standard `gitformat-pack(5)` delta instructions to `base`, returning `false` on any
  ## size mismatch, OOM-bomb `target_size > maxTargetBytes`, reserved opcode (`0x00`), truncated
  ## operand, or out-of-range copy slice.
  var pos = 0
  var expectedSrcSize = 0
  var expectedDstSize = 0
  if not readGitDeltaSizeVarint(delta, pos, expectedSrcSize):
    return false
  if expectedSrcSize != base.len:
    return false
  if not readGitDeltaSizeVarint(delta, pos, expectedDstSize):
    return false
  if expectedDstSize < 0 or expectedDstSize > maxTargetBytes:
    return false
  if expectedDstSize > 0 and pos >= delta.len:
    return false

  outTarget = newSeqOfCap[byte](min(expectedDstSize, max(64, base.len + delta.len)))
  while pos < delta.len:
    let cmd = delta[pos]
    inc pos
    if (cmd and 0x80'u8) != 0'u8:
      var cpOff = 0'u32
      var cpSize = 0'u32
      if (cmd and 0x01'u8) != 0'u8:
        if pos >= delta.len: return false
        cpOff = cpOff or uint32(delta[pos]); inc pos
      if (cmd and 0x02'u8) != 0'u8:
        if pos >= delta.len: return false
        cpOff = cpOff or (uint32(delta[pos]) shl 8); inc pos
      if (cmd and 0x04'u8) != 0'u8:
        if pos >= delta.len: return false
        cpOff = cpOff or (uint32(delta[pos]) shl 16); inc pos
      if (cmd and 0x08'u8) != 0'u8:
        if pos >= delta.len: return false
        cpOff = cpOff or (uint32(delta[pos]) shl 24); inc pos

      if (cmd and 0x10'u8) != 0'u8:
        if pos >= delta.len: return false
        cpSize = cpSize or uint32(delta[pos]); inc pos
      if (cmd and 0x20'u8) != 0'u8:
        if pos >= delta.len: return false
        cpSize = cpSize or (uint32(delta[pos]) shl 8); inc pos
      if (cmd and 0x40'u8) != 0'u8:
        if pos >= delta.len: return false
        cpSize = cpSize or (uint32(delta[pos]) shl 16); inc pos

      if cpSize == 0'u32:
        cpSize = 0x10000'u32

      if uint64(cpOff) + uint64(cpSize) > uint64(base.len):
        return false
      if int(cpSize) > expectedDstSize - outTarget.len:
        return false
      let start = int(cpOff)
      for i in 0 ..< int(cpSize):
        outTarget.add(base[start + i])

    elif cmd != 0'u8:
      let insLen = int(cmd)
      if insLen > delta.len - pos:
        return false
      if insLen > expectedDstSize - outTarget.len:
        return false
      for i in 0 ..< insLen:
        outTarget.add(delta[pos + i])
      pos += insLen

    else:
      # cmd == 0x00 is strictly reserved/invalid in Git's patch-delta.c!
      return false

  outTarget.len == expectedDstSize

# ---------------------------------------------------------------------------
# 4. Pure-Nim Git Packfile v2 (`PACK` + `OFS_DELTA` / `REF_DELTA` + RFC 1950 Zlib)
# ---------------------------------------------------------------------------

func adler32Checksum*(data: openArray[byte]): uint32 =
  ## RFC 1950 Adler-32 rolling checksum modulo `65521` (`PrimeCunningham65521`!).
  var s1 = 1'u32
  var s2 = 0'u32
  var i = 0
  while i < data.len:
    let blkEnd = min(data.len, i + 5552)
    while i < blkEnd:
      s1 += uint32(data[i])
      s2 += s1
      inc i
    s1 = s1 mod PrimeCunningham65521
    s2 = s2 mod PrimeCunningham65521
  (s2 shl 16) or s1

func zlibWrapStored*(raw: openArray[byte]): seq[byte] =
  ## Valid RFC 1950 zlib stream using non-compressed Deflate stored blocks (`BTYPE = 00`),
  ## accepted natively by `git index-pack --strict`, `gix`, and `zlib`.
  let numBlocks = max(1, (raw.len + 65534) div 65535)
  result = newSeqOfCap[byte](2 + numBlocks * 5 + raw.len + 4)
  result.add(0x78'u8)
  result.add(0x01'u8) ## (0x78 << 8 | 0x01) == 30721, divisible by 31!

  if raw.len == 0:
    result.add(0x01'u8) ## BFINAL=1, BTYPE=00
    result.add(0x00'u8); result.add(0x00'u8)
    result.add(0xFF'u8); result.add(0xFF'u8)
  else:
    var off = 0
    while off < raw.len:
      let chunk = min(65535, raw.len - off)
      let isFinal = (off + chunk == raw.len)
      result.add(if isFinal: 0x01'u8 else: 0x00'u8)
      let uLen = uint16(chunk)
      let nLen = not uLen
      result.add(byte(uLen and 0xFF'u16))
      result.add(byte((uLen shr 8) and 0xFF'u16))
      result.add(byte(nLen and 0xFF'u16))
      result.add(byte((nLen shr 8) and 0xFF'u16))
      for k in 0 ..< chunk:
        result.add(raw[off + k])
      off += chunk

  let ad = adler32Checksum(raw)
  result.add(byte((ad shr 24) and 0xFF'u32))
  result.add(byte((ad shr 16) and 0xFF'u32))
  result.add(byte((ad shr 8) and 0xFF'u32))
  result.add(byte(ad and 0xFF'u32))

func appendPackEntryTypeSize*(dst: var seq[byte], objType: uint8, uncompressedLen: int) =
  doAssert objType in {GitObjCommit, GitObjTree, GitObjBlob, GitObjTag, GitObjOfsDelta, GitObjRefDelta}
  doAssert uncompressedLen >= 0
  var sz = uint64(uncompressedLen)
  var first = ((objType and 0x07'u8) shl 4) or byte(sz and 0x0F'u64)
  sz = sz shr 4
  if sz > 0'u64:
    dst.add(first or 0x80'u8)
    while sz > 0'u64:
      var b = byte(sz and 0x7F'u64)
      sz = sz shr 7
      if sz > 0'u64:
        b = b or 0x80'u8
      dst.add(b)
  else:
    dst.add(first)

func appendGitOfsDeltaOffset*(dst: var seq[byte], relOffset: int) =
  ## Appends Git's bijective `-1`-biased big-endian `OBJ_OFS_DELTA` negative offset varint.
  doAssert relOffset > 0
  var buf: array[10, byte]
  var pos = 9
  buf[pos] = byte(uint64(relOffset) and 0x7F'u64)
  var cur = uint64(relOffset) shr 7
  while cur > 0'u64:
    dec pos
    dec cur ## Git's -1 continuation bias (`pack-write.c`)
    buf[pos] = byte(0x80'u64 or (cur and 0x7F'u64))
    cur = cur shr 7
  for i in pos .. 9:
    dst.add(buf[i])

func readGitOfsDeltaOffset*(src: openArray[byte], pos: var int, relOffsetOut: var int): bool =
  if pos >= src.len:
    return false
  var c = src[pos]
  inc pos
  var ofs = uint64(c and 0x7F'u8)
  while (c and 0x80'u8) != 0'u8:
    if pos >= src.len or ofs > (uint64(high(int)) shr 7):
      return false
    ofs += 1'u64
    c = src[pos]
    inc pos
    ofs = (ofs shl 7) + uint64(c and 0x7F'u8)
  if ofs == 0'u64 or ofs > uint64(high(int)):
    return false
  relOffsetOut = int(ofs)
  true

func buildGitPackV2Body(entries: openArray[GitPackInputEntry]): seq[byte] =
  ## Pack v2 header + entries, without the hash-algorithm-specific trailer.
  result = newSeqOfCap[byte](12 + entries.len * 64 + 32)
  # 12-byte PACK v2 header
  result.add(byte(ord('P'))); result.add(byte(ord('A')))
  result.add(byte(ord('C'))); result.add(byte(ord('K')))
  result.add(0x00'u8); result.add(0x00'u8); result.add(0x00'u8); result.add(0x02'u8)
  let n = uint32(entries.len)
  result.add(byte((n shr 24) and 0xFF'u32))
  result.add(byte((n shr 16) and 0xFF'u32))
  result.add(byte((n shr 8) and 0xFF'u32))
  result.add(byte(n and 0xFF'u32))

  var entryOffsets = newSeq[int](entries.len)
  for idx, ent in entries:
    entryOffsets[idx] = result.len
    case ent.kind
    of gpikRawObject:
      result.appendPackEntryTypeSize(ent.objType, ent.rawBody.len)
      let z = zlibWrapStored(ent.rawBody)
      for b in z: result.add(b)
    of gpikOfsDelta:
      doAssert ent.baseEntryIndex >= 0 and ent.baseEntryIndex < idx
      let relOfs = entryOffsets[idx] - entryOffsets[ent.baseEntryIndex]
      result.appendPackEntryTypeSize(GitObjOfsDelta, ent.ofsDeltaBytes.len)
      result.appendGitOfsDeltaOffset(relOfs)
      let z = zlibWrapStored(ent.ofsDeltaBytes)
      for b in z: result.add(b)
    of gpikRefDelta:
      result.appendPackEntryTypeSize(GitObjRefDelta, ent.refDeltaBytes.len)
      for b in ent.baseOid: result.add(b)
      let z = zlibWrapStored(ent.refDeltaBytes)
      for b in z: result.add(b)

func buildGitPackV2Sha256*(entries: openArray[GitPackInputEntry]): seq[byte] =
  ## Builds a complete, `git --object-format=sha256 index-pack --strict`-verifiable Pack v2 stream!
  result = buildGitPackV2Body(entries)
  # 32-byte SHA-256 pack trailer
  let trailer = sha256Digest(result)
  for b in trailer:
    result.add(b)

func buildGitPackV2Sha1*(entries: openArray[GitPackInputEntry]): seq[byte] =
  ## Same Pack v2 stream with a 20-byte SHA-1 trailer for `--object-format=sha1` repositories.
  ## `gpikRefDelta` carries 32-byte base ids and is therefore not valid here.
  for ent in entries:
    doAssert ent.kind != gpikRefDelta, "REF_DELTA is not supported in SHA-1 pack export"
  result = buildGitPackV2Body(entries)
  let trailer = sha1Digest(result)
  for b in trailer:
    result.add(b)

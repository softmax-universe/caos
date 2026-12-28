## Comprehensive Unit, Max-Byte Boundary, Adversarial Tamper, Standard Git Pack-Delta
## (`git index-pack --strict` Interop), Two-Gear `Liquid -> Sealed`, and Two-Stage GC Suite
## for RoCAOS (`P = 83`).

import std/[os, osproc, random, sets, strformat, strutils, tables]
import ../src/[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store]

proc toBytes(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  for i, ch in s: result[i] = byte(ord(ch))

proc filledBytes(n: int, val: byte): seq[byte] =
  result = newSeq[byte](n)
  for i in 0 ..< n: result[i] = val

proc testAlphabetAndRotors() =
  echo "[Suite 1] P=83 safe alphabet, 6,889-pair symmetric bijection, and F_83[i] 84-step unit circle..."
  doAssert Alpha83.len == 83
  const forbidden = {'"', '\'', '\\', '`', '$', '/', '?', '#', '&', '*', '%', ' '}
  for ch in Alpha83:
    doAssert ch notin forbidden
    doAssert ord(ch) in 0x21 .. 0x7E

  var seenPairs = initHashSet[tuple[u, v: uint8]]()
  for c in 0'u8 ..< 83'u8:
    for th in 0'u8 ..< 83'u8:
      let (u, v) = encodePair83(c, th)
      doAssert (u, v) notin seenPairs
      seenPairs.incl((u, v))
      let (c2, th2) = decodePair83(u, v)
      doAssert c2 == c and th2 == th
      for delta in [0, 1, 17, 42, 82, -19]:
        let (chU, chV) = counterRotatePairChars(Alpha83[u], Alpha83[v], delta)
        let (cRot, thRot) = decodePair83(uint8(Decode83[ord(chU)]), uint8(Decode83[ord(chV)]))
        doAssert cRot == c
        doAssert thRot == mod83(int(th) + 2 * delta)
  doAssert seenPairs.len == 83 * 83

  var seenAngles = initHashSet[ComplexF83]()
  let basePair: ComplexF83 = (37'u8, 61'u8)
  let baseNorm = cnorm83(basePair)
  for step in 0 ..< 84:
    doAssert cnorm83(UnitCircle84[step]) == 1'u8
    doAssert UnitCircle84[step] notin seenAngles
    seenAngles.incl(UnitCircle84[step])
    let (ru, rv) = circularRotatePair(basePair.re, basePair.im, step)
    doAssert cnorm83((ru, rv)) == baseNorm
  doAssert seenAngles.len == 84
  doAssert circularRotatePair(basePair.re, basePair.im, 84) == (basePair.re, basePair.im)

proc testAll0xFFBoundaries() =
  echo "[Suite 2] Max-entropy all-0xFF boundary round-trips across all cell modes..."
  var maxIp: OverlayIPv6
  for i in 0 ..< 16: maxIp[i] = 0xFF'u8
  let maxPath: ArgTreeCoords5 = [82'u8, 82'u8, 82'u8, 82'u8, 82'u8]

  let maxTarget = filledBytes(64, 0xFF'u8)
  let c0 = makeHeadCell(uvGrant, MaxReaderAcl - 1'u32, 18, 864'u16, maxTarget,
                        maxIp, maxPath, routeFlags = 31'u8)
  let i0 = inspectCell(c0)
  doAssert i0.validAlphabet and i0.integrityOk and i0.kind == ckHeadPointer
  doAssert i0.readerAcl == MaxReaderAcl - 1'u32
  doAssert i0.ipv6 == maxIp and i0.routeFlags == 31'u8
  doAssert i0.argPath == maxPath and i0.trailingDataCells == 18

  let key = filledBytes(32, 0xFF'u8)
  let sec17 = filledBytes(17, 0xFF'u8)
  let c1 = makeProtectedInlineCell(uvGrant, MaxReaderAcl - 1'u32, MaxMode1Nonce - 1'u32, sec17, key)
  let i1 = inspectCell(c1)
  doAssert i1.validAlphabet and i1.integrityOk and i1.kind == ckProtectedInline
  var dec1: seq[byte]
  doAssert decryptProtectedInlineCell(c1, key, dec1)
  doAssert dec1 == sec17

  for blen in [0, 1, 17, 31, 32]:
    let b = filledBytes(blen, 0xFF'u8)
    let c2 = makeWideInlineCell(uvPut, MaxReaderAcl - 1'u32, b)
    let i2 = inspectCell(c2)
    doAssert i2.validAlphabet and i2.integrityOk and i2.kind == ckWideInline
    doAssert i2.inlinePayload == b

  for blen in [0, 1, 16, 27, 28]:
    let b = filledBytes(blen, 0xFF'u8)
    let c50 = makeArgTreeInlineCell(uvCurry, MaxReaderAcl - 1'u32, b, maxPath)
    let i50 = inspectCell(c50)
    doAssert i50.validAlphabet and i50.integrityOk and i50.kind == ckArgTreeInline
    doAssert i50.inlinePayload == b and i50.argPath == maxPath

  var maxChunk48: array[48, byte]
  for i in 0 ..< 48: maxChunk48[i] = 0xFF'u8
  let c3 = makeDataContinuationCell(17, maxChunk48, 0xFFFF'u16)
  var gotSlot: int
  var gotChunk: array[48, byte]
  var gotLink: uint16
  doAssert unpackDataContinuationCell(c3, gotSlot, gotChunk, gotLink)
  doAssert gotSlot == 17 and gotChunk == maxChunk48 and gotLink == 0xFFFF'u16

  for plen in [0, 1, 32, 33, 47, 48, 49, 294, 863, 864]:
    let pay = filledBytes(plen, 0xFF'u8)
    let cells = encodeSinglePacketCommit(uvPut, 777'u32, pay, maxIp, maxPath)
    let scan = scanAndUnpackCells(cells)
    doAssert scan.corruptedCellIndices.len == 0 and scan.orphanDataCellIndices.len == 0
    doAssert scan.commits.len == 1
    doAssert scan.commits[0].payload == pay

proc testRotaryRehomingCurryingAndAdversarialTamper() =
  echo "[Suite 3] O(1) IPv6 re-homing, ArgTree currying/LCA, and 1,000/1,000 adversarial tamper rejections..."
  let ipA = deriveOverlayIpv6(toBytes("ed25519-pub-coglet-alpha"), 1'u16)
  let ipB = deriveOverlayIpv6(toBytes("ed25519-pub-coglet-beta"), 2'u16)
  doAssert ipA[0] == 0xFD'u8 and ipB[0] == 0xFD'u8 and ipA != ipB

  let pathBase: ArgTreeCoords5 = [3'u8, 14'u8, 15'u8, 9'u8, 26'u8]
  let body = toBytes("model.layers.12.attn.rope_theta=500000.0;dtype=bfloat16")
  let cellsA = encodeSinglePacketCommit(uvPut, 4242'u32, body, ipA, pathBase)
  doAssert cellsA.len == 3

  let rehomedHead = curryCellArgPath(rehomeCellIpv6(cellsA[0], ipB, 19'u8), 1, 20)
  doAssert rehomedHead != cellsA[0]
  doAssert canonicalC(rehomedHead) == canonicalC(cellsA[0])
  let infoB = inspectCell(rehomedHead)
  doAssert infoB.integrityOk and infoB.ipv6 == ipB and infoB.routeFlags == 19'u8
  doAssert infoB.argPath == [3'u8, 34'u8, 15'u8, 9'u8, 26'u8]
  doAssert argTreeLcaDepth(pathBase, infoB.argPath) == 1

  let scalarCell = makeArgTreeInlineCell(uvPut, 99'u32, toBytes("--lr=3.0e-4"), [1'u8, 2'u8, 3'u8, 0'u8, 0'u8])
  let curriedScalar = curryCellArgPath(scalarCell, 0, 10)
  doAssert canonicalC(curriedScalar) == canonicalC(scalarCell)
  let scInfo = inspectCell(curriedScalar)
  doAssert scInfo.integrityOk and scInfo.inlinePayload == toBytes("--lr=3.0e-4")
  doAssert scInfo.argPath == [11'u8, 2'u8, 3'u8, 0'u8, 0'u8]

  let pDeep1 = foldDeepArgTreePath([1, 2, 3, 4, 5, 6, 7, 8, 9])
  let pDeep2 = foldDeepArgTreePath([2, 2, 3, 4, 5, 6, 7, 8, 9])
  let pDeep3 = foldDeepArgTreePath([1, 2, 3, 4, 6, 6, 7, 8, 9])
  doAssert pDeep1[0] != pDeep2[0]
  doAssert pDeep1[4] != pDeep3[4]

  var rng = initRand(0x526F43414F53'i64)
  let readerKey = toBytes("capability-secret-key-acl-4242")
  let wrongKey = toBytes("capability-secret-key-acl-9999")
  let protCell = makeProtectedInlineCell(uvGrant, 4242'u32, 12345'u32, toBytes("token=topsecret!"), readerKey)

  var wrongOut: seq[byte]
  doAssert not decryptProtectedInlineCell(protCell, wrongKey, wrongOut)

  for trial in 0 ..< 1000:
    var tampered = if (trial and 1) == 0: protCell else: scalarCell
    let lockedPair =
      if (trial and 1) == 0: rng.rand(0 .. 8)
      else: rng.rand(0 .. 5)
    let shift = rng.rand(1 .. 82)
    shiftPairThetaInPlace(tampered, lockedPair, shift)
    doAssert canonicalC(tampered) == canonicalC(if (trial and 1) == 0: protCell else: scalarCell)
    let tInfo = inspectCell(tampered)
    doAssert not tInfo.integrityOk, "Locked phase tamper was not rejected on trial " & $trial
    if (trial and 1) == 0:
      doAssert not decryptProtectedInlineCell(tampered, readerKey, wrongOut)

proc testIfItFitsItSitsAndCorruptionResync() =
  echo "[Suite 4] Zero-padding K x 64 B 'If It Fits, It Sits' framing & mid-packet 1-cell corruption resync..."
  let ipSrc = deriveOverlayIpv6(toBytes("src-node"))
  let ipDst = deriveOverlayIpv6(toBytes("dst-node"))
  var zeroPath: ArgTreeCoords5

  var pb = initPacketBuilder(ipSrc, ipDst)
  let cInline = encodeSinglePacketCommit(uvPut, 1'u32, toBytes("hi"), ipDst, zeroPath)
  doAssert cInline.len == 1
  pb.pushCommitCells(cInline)
  pb.flushOpenPacket()
  doAssert pb.flushed.len == 1
  doAssert packetPayloadBytes(pb.flushed[0]) == 64
  doAssert packetWireBytes(pb.flushed[0]) == 128

  var pb2 = initPacketBuilder(ipSrc, ipDst)
  let cm10a = encodeSinglePacketCommit(uvPut, 1'u32, filledBytes(432, 0x11'u8), ipDst, zeroPath)
  let cm9   = encodeSinglePacketCommit(uvPut, 1'u32, filledBytes(384, 0x22'u8), ipDst, zeroPath)
  let cm12  = encodeSinglePacketCommit(uvPut, 1'u32, filledBytes(528, 0x33'u8), ipDst, zeroPath)
  let cm10b = encodeSinglePacketCommit(uvPut, 1'u32, filledBytes(432, 0x44'u8), ipDst, zeroPath)
  doAssert cm10a.len == 10 and cm9.len == 9 and cm12.len == 12 and cm10b.len == 10

  pb2.pushCommitCells(cm10a)
  pb2.pushCommitCells(cm9)
  pb2.pushCommitCells(cm12)
  pb2.pushCommitCells(cm10b)
  pb2.flushOpenPacket()

  doAssert pb2.flushed.len == 3
  doAssert pb2.flushed[0].cells.len == 19 and packetWireBytes(pb2.flushed[0]) == 1280
  doAssert pb2.flushed[1].cells.len == 12 and packetPayloadBytes(pb2.flushed[1]) == 12 * 64
  doAssert pb2.flushed[2].cells.len == 10 and packetPayloadBytes(pb2.flushed[2]) == 10 * 64

  var mixed: seq[RoCaosCell]
  let commitA = encodeSinglePacketCommit(uvPut, 7'u32, toBytes("alpha-inline"), ipDst, zeroPath)
  let commitB = encodeSinglePacketCommit(uvPut, 7'u32, filledBytes(120, 0xAB'u8), ipDst, zeroPath)
  let commitC = encodeSinglePacketCommit(uvPut, 7'u32, filledBytes(40, 0xCD'u8), ipDst, zeroPath)
  for c in commitA: mixed.add(c)
  for c in commitB: mixed.add(c)
  for c in commitC: mixed.add(c)

  var badHeadStream = mixed
  badHeadStream[1][0] = ' '
  let res1 = scanAndUnpackCells(badHeadStream)
  doAssert res1.corruptedCellIndices == @[1]
  doAssert res1.orphanDataCellIndices == @[2, 3, 4]
  doAssert res1.commits.len == 2
  doAssert res1.commits[0].payload == toBytes("alpha-inline")
  doAssert res1.commits[1].payload == filledBytes(40, 0xCD'u8)

  var badDataStream = mixed
  badDataStream[3][10] = (if badDataStream[3][10] == '!': '@' else: '!')
  let res2 = scanAndUnpackCells(badDataStream)
  doAssert res2.corruptedCellIndices.len >= 1
  var seenBad = initHashSet[int]()
  for bIdx in res2.corruptedCellIndices:
    doAssert bIdx notin seenBad, "Duplicate index in corruptedCellIndices: " & $bIdx
    seenBad.incl(bIdx)
  doAssert res2.commits.len == 2
  doAssert res2.commits[0].payload == toBytes("alpha-inline")
  doAssert res2.commits[1].payload == filledBytes(40, 0xCD'u8)

proc testStandardGitPackDeltaAndLiveGitIndexPackInterop() =
  echo "[Suite 5] Standard gitformat-pack(5) COPY/INSERT delta, 64KiB 0x10000 boundary, single-packet REF_DELTA & live `/usr/bin/git index-pack --strict`..."
  var rng = initRand(20261227'i64)
  var fileV1 = newSeq[byte](32768)
  for i in 0 ..< fileV1.len:
    fileV1[i] = byte(rng.rand(0 .. 255))

  # Scattered unaligned edits: +5 B at offset 120, delete 19 B at offset 9,111, +13 B at offset 25,000
  let ins1 = toBytes("NEW5!")
  let ins2 = toBytes("PATCHED_13_BY")
  var fileV2 = newSeqOfCap[byte](fileV1.len + 10)
  for i in 0 ..< 120: fileV2.add(fileV1[i])
  for b in ins1: fileV2.add(b)
  for i in 120 ..< 9111: fileV2.add(fileV1[i])
  for i in (9111 + 19) ..< 25000: fileV2.add(fileV1[i])
  for b in ins2: fileV2.add(b)
  for i in 25000 ..< fileV1.len: fileV2.add(fileV1[i])

  let delta12 = createGitDelta(fileV1, fileV2)
  # 32 KiB file with 3 scattered edits compresses to a < 80-byte Git delta -> fits in ONE 3-cell RoCAOS packet!
  doAssert delta12.len < 80, "Expected compact Git delta < 80 B, got " & $delta12.len
  var patchedV2: seq[byte]
  doAssert applyGitDelta(fileV1, delta12, patchedV2)
  doAssert patchedV2 == fileV2

  # Test Git's exact `cp_size == 0 => 0x10000` (65,536-byte COPY) rule in patch-delta.c!
  var big70k = newSeq[byte](70000)
  for i in 0 ..< big70k.len: big70k[i] = byte(rng.rand(0 .. 255))
  var big70kEdited = big70k
  big70kEdited.add(toBytes("TAIL7"))
  let delta70k = createGitDelta(big70k, big70kEdited)
  doAssert delta70k.len < 32 ## Uses 1-byte `0x80` (COPY 0, 65536) + COPY(65536, 4464) + INSERT(5)!
  var patched70k: seq[byte]
  doAssert applyGitDelta(big70k, delta70k, patched70k)
  doAssert patched70k == big70kEdited

  # Corrupt delta checks: reserved opcode `0x00`, wrong base size, out-of-bounds COPY, and OOM-bomb target_size MUST fail!
  var tmpOut: seq[byte]
  doAssert not applyGitDelta(fileV1[0 ..< 100], delta12, tmpOut) ## Base size mismatch
  var manualBadZero: seq[byte]
  manualBadZero.appendGitDeltaSizeVarint(16)
  manualBadZero.appendGitDeltaSizeVarint(16)
  manualBadZero.add(0x00'u8) ## Reserved 0x00 opcode
  doAssert not applyGitDelta(filledBytes(16, 1'u8), manualBadZero, tmpOut)

  var manualOobCopy: seq[byte]
  manualOobCopy.appendGitDeltaSizeVarint(16)
  manualOobCopy.appendGitDeltaSizeVarint(16)
  emitGitCopy(manualOobCopy, 8, 16) ## Copy [8..24) out-of-bounds on 16-byte base!
  doAssert not applyGitDelta(filledBytes(16, 1'u8), manualOobCopy, tmpOut)

  var manualOomBomb: seq[byte]
  manualOomBomb.appendGitDeltaSizeVarint(16)
  manualOomBomb.appendGitDeltaSizeVarint(512 * 1024 * 1024) ## 512 MiB > 64 MiB default cap!
  manualOomBomb.add(0x01'u8); manualOomBomb.add(0x41'u8)
  doAssert not applyGitDelta(filledBytes(16, 1'u8), manualOomBomb, tmpOut)

  # Single-packet `uvDeltaPut` framing check (`3 x 64 B = 192 B` for a 32 KiB file edit!)
  let ipSrc = deriveOverlayIpv6(toBytes("delta-src"))
  let ipDst = deriveOverlayIpv6(toBytes("delta-dst"))
  let path: ArgTreeCoords5 = [5'u8, 1'u8, 0'u8, 0'u8, 0'u8]
  let baseOid = gitBlobDigestOnly(fileV1)
  let deltaCells = encodeGitRefDeltaCommit(11'u32, baseOid, delta12, ipDst, path)
  doAssert deltaCells.len <= 4 ## <= 256 B wire payload for a 3-edit 32 KiB file update!
  var pb = initPacketBuilder(ipSrc, ipDst)
  pb.pushCommitCells(deltaCells)
  pb.flushOpenPacket()
  doAssert pb.flushed.len == 1 and packetWireBytes(pb.flushed[0]) <= 320

  # Live `/usr/bin/git --object-format=sha256 index-pack --strict` & `git cat-file` verification!
  let store = newRoCaosStore(graceEpochs = 2, ringKind = rmkCunningham65521)
  discard store.registerHandle("interop/git", mrArgTreeCurry, ownerAcl = 11'u32)

  # Write V1 (32 KiB bulk base), then apply V2 and V3 as single-packet Git `uvDeltaPut` commits, plus an inline ArgTree file!
  var fileV3 = fileV2
  fileV3[500] = fileV3[500] xor 0xFF'u8
  fileV3.add(toBytes("V3_FOOTER"))

  doAssert store.putBulkOrGitDeltaToHandle("interop/git", "src/engine.bin", fileV1, path, ipDst, hlcTick = 1'u64).ok
  let rV2 = store.putBulkOrGitDeltaToHandle("interop/git", "src/engine.bin", fileV2, path, ipDst, hlcTick = 2'u64)
  doAssert rV2.ok and rV2.usedGitDelta and rV2.wireCells.len <= 4
  let rV3 = store.putBulkOrGitDeltaToHandle("interop/git", "src/engine.bin", fileV3, path, ipDst, hlcTick = 3'u64)
  doAssert rV3.ok and rV3.usedGitDelta and rV3.wireCells.len <= 3
  doAssert store.putBulkOrGitDeltaToHandle("interop/git", "cfg/mode.arg", toBytes("fast-pack-delta"),
                                           [1'u8, 2'u8, 0'u8, 0'u8, 0'u8], ipDst, hlcTick = 4'u64).ok

  let (exportedRootOid, packBytes) = store.exportHandleAsGitPackV2("interop/git")
  let tmpRepo = getTempDir() / ("rocaos_git_pack_check_" & $getCurrentProcessId())
  removeDir(tmpRepo)
  createDir(tmpRepo)
  defer: removeDir(tmpRepo)

  let (initOut, initRc) = execCmdEx(&"/usr/bin/git init --bare --object-format=sha256 {quoteShell(tmpRepo)}")
  doAssert initRc == 0, "git init failed: " & initOut

  let packPath = tmpRepo / "objects" / "pack" / "pack-rocaos.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packPath, packStr)

  let (idxOut, idxRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(tmpRepo)} index-pack --strict {quoteShell(packPath)}")
  doAssert idxRc == 0, "Upstream `git index-pack --strict` rejected RoCAOS packv2 delta stream: " & idxOut

  let (fsckOut, fsckRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(tmpRepo)} fsck --full")
  doAssert fsckRc == 0, "Upstream `git fsck --full` failed: " & fsckOut

  let rootHex = digestToHex(exportedRootOid)
  let (lsOut, lsRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(tmpRepo)} ls-tree -r {rootHex}")
  doAssert lsRc == 0 and "src/engine.bin" in lsOut and "cfg/mode.arg" in lsOut, "git ls-tree mismatch: " & lsOut

  let v3BlobHex = digestToHex(gitBlobDigestOnly(fileV3))
  let (catSizeOut, catSizeRc) = execCmdEx(&"/usr/bin/git --git-dir={quoteShell(tmpRepo)} cat-file -s {v3BlobHex}")
  doAssert catSizeRc == 0 and catSizeOut.strip() == $fileV3.len, "Chained OFS_DELTA size mismatch in upstream git!"

proc testSl2NonCommutativeAstSplicing() =
  echo "[Suite 6] SL_2(F_{2^64-59}) determinant-1 non-commutativity & O(1) division-free deep AST splice..."
  let mLet  = sl2FromToken("(let")
  let mX    = sl2FromToken("x")
  let mOld  = sl2Mul(sl2FromToken("(+"), sl2Mul(sl2FromToken("a"), sl2FromToken("b)")))
  let mNew  = sl2Mul(sl2FromToken("(*"), sl2Mul(sl2FromToken("a"), sl2FromToken("c)")))
  let mBody = sl2Mul(sl2FromToken("(-"), sl2Mul(sl2FromToken("x"), sl2FromToken("1))")))

  doAssert sl2Determinant(mLet) == 1'u64
  doAssert sl2Determinant(mOld) == 1'u64
  doAssert sl2Determinant(mNew) == 1'u64
  doAssert sl2Mul(mLet, mX) != sl2Mul(mX, mLet)

  let invOld = sl2Inverse(mOld)
  doAssert sl2Mul(mOld, invOld) == sl2Identity()

  let prefix = sl2Mul(mLet, mX)
  let wholeOld = sl2Mul(sl2Mul(prefix, mOld), mBody)
  let expectedWholeNew = sl2Mul(sl2Mul(prefix, mNew), mBody)
  let splicedWholeNew = sl2SpliceSubexpr(wholeOld, prefix, mOld, mNew)
  doAssert splicedWholeNew == expectedWholeNew
  doAssert sl2Determinant(splicedWholeNew) == 1'u64

proc testStoreLiquidToSealedMergesGcAndGitEdge() =
  echo "[Suite 7] 4 KiB slab store, canonical-c dedup, Liquid->Sealed 50x amortization, 3-way conflict, delta-chain GC & Git export..."
  let store = newRoCaosStore(graceEpochs = 2, ringKind = rmkFermat65537)
  let hTree = store.registerHandle("exp/argtree", mrArgTreeCurry, ownerAcl = 101'u32)
  let origCoreKey = hTree.coreKey

  let ip1 = deriveOverlayIpv6(toBytes("worker-1"))
  let ip2 = deriveOverlayIpv6(toBytes("worker-2"))

  for step in 0 ..< 50:
    let cells = encodeSinglePacketCommit(uvPut, 101'u32, toBytes("scratch-iter-" & $step),
                                         ip1, [0'u8, 0'u8, 0'u8, 0'u8, 1'u8], preferArgTreeInline = true)
    let cm = scanAndUnpackCells(cells).commits[0]
    let ar = store.applyCommitToHandle("exp/argtree", cm, path = "tmp/scratch.txt", hlcTick = uint64(step + 1))
    doAssert ar.ok
  doAssert store.deleteHandleEntry("exp/argtree", "tmp/scratch.txt")

  let files = [
    ("cfg/lr.txt", toBytes("3e-4"), [1'u8, 1'u8, 0'u8, 0'u8, 0'u8]),
    ("cfg/opt/beta.txt", toBytes("0.9,0.95"), [1'u8, 2'u8, 1'u8, 0'u8, 0'u8]),
    ("src/kernel.nim", toBytes("proc fwd*(x: float): float = x * x + 1.0 # >32B single-packet commit"), [2'u8, 1'u8, 0'u8, 0'u8, 0'u8])
  ]
  for idx, f in files:
    let cells = encodeSinglePacketCommit(uvPut, 101'u32, f[1], ip1, f[2], preferArgTreeInline = true)
    let cm = scanAndUnpackCells(cells).commits[0]
    let ar = store.applyCommitToHandle("exp/argtree", cm, path = f[0], hlcTick = uint64(100 + idx))
    doAssert ar.ok

  let dupCellsFromIp2 = encodeSinglePacketCommit(uvPut, 101'u32, files[2][1], ip2, [9'u8, 9'u8, 0'u8, 0'u8, 0'u8])
  let dupCm = scanAndUnpackCells(dupCellsFromIp2).commits[0]
  let dupRes = store.applyCommitToHandle("exp/argtree", dupCm, path = "mirror/kernel.nim",
                                         hlcTick = 200'u64, ingressSrcIpv6 = ip2, sealIngressIpv6 = true)
  doAssert dupRes.ok and dupRes.dedupHit
  doAssert store.stats.interiorGitTreesCreated == 0

  let (sealCell, netDiffs) = store.sealHandle("exp/argtree")
  doAssert netDiffs == 4
  doAssert hTree.coreKey == origCoreKey
  let sealInfo = inspectCell(sealCell)
  doAssert sealInfo.integrityOk and sealInfo.kind == ckSisSeal

  let hijackRes = store.applyCommitToHandle("exp/argtree", dupCm, path = "hijack",
                                            claimedReducer = mrLwwRegister, checkClaimedReducer = true)
  doAssert not hijackRes.ok and store.stats.reducerHijacksRejected == 1

  # Strict 3-way conflict test
  discard store.registerHandle("doc/spec", mrStrict3Way, ownerAcl = 77'u32)
  let baseCells = encodeSinglePacketCommit(uvPut, 77'u32, toBytes("v1-base"), ip1, [0'u8, 0'u8, 0'u8, 0'u8, 0'u8])
  let baseCm = scanAndUnpackCells(baseCells).commits[0]
  let rBase = store.applyCommitToHandle("doc/spec", baseCm, path = "spec.md")
  doAssert rBase.ok
  let baseC = canonicalC(rBase.appliedCell)

  let editACells = encodeSinglePacketCommit(uvPut, 77'u32, toBytes("v2-alice"), ip1, [0'u8, 0'u8, 0'u8, 0'u8, 0'u8])
  let editACm = scanAndUnpackCells(editACells).commits[0]
  let rAlice = store.applyCommitToHandle("doc/spec", editACm, path = "spec.md",
                                         expectedParentC = baseC, hasExpectedParent = true)
  doAssert rAlice.ok

  let editBCells = encodeSinglePacketCommit(uvPut, 77'u32, toBytes("v2-bob"), ip2, [0'u8, 0'u8, 0'u8, 0'u8, 0'u8])
  let editBCm = scanAndUnpackCells(editBCells).commits[0]
  let rBob = store.applyCommitToHandle("doc/spec", editBCm, path = "spec.md",
                                       expectedParentC = baseC, hasExpectedParent = true)
  doAssert (not rBob.ok) and rBob.conflictEmitted
  let cInfo = inspectCell(rBob.conflictCell)
  doAssert cInfo.integrityOk and cInfo.kind == ckMergeConflict and cInfo.epochOrSyndrome == 1'u32

  # Two-stage GC + revival
  let orphanPayload = toBytes("transient-revivable-artifact-payload-bytes")
  let orphanCells = encodeSinglePacketCommit(uvPut, 101'u32, orphanPayload, ip1, [4'u8, 0'u8, 0'u8, 0'u8, 0'u8])
  let orphanCm = scanAndUnpackCells(orphanCells).commits[0]
  let orphanC = orphanCm.headInfo.c
  doAssert store.applyCommitToHandle("exp/argtree", orphanCm, path = "gc/target.bin").ok
  doAssert store.deleteHandleEntry("exp/argtree", "gc/target.bin")

  doAssert store.sweepGcStage1Tombstone() >= 1
  doAssert store.objects[orphanC].lifecycle == olcTombstoned

  let revRes = store.applyCommitToHandle("exp/argtree", orphanCm, path = "gc/revived.bin")
  doAssert revRes.ok and revRes.dedupHit
  doAssert store.objects[orphanC].lifecycle == olcLive
  doAssert store.stats.revivedObjects >= 1

  doAssert store.deleteHandleEntry("exp/argtree", "gc/revived.bin")
  discard store.sweepGcStage1Tombstone()
  store.advanceEpoch()
  doAssert store.sweepGcStage2Reclaim() == 0
  store.advanceEpoch()
  doAssert store.sweepGcStage2Reclaim() >= 1
  doAssert store.objects[orphanC].lifecycle == olcReclaimed

  # Delta-base GC pinning test: writing a 6 KiB base V1 and then editing to V2 via Git REF_DELTA
  # MUST keep V1 pinned (`refCount >= 1`, `olcLive`) across GC sweeps while V2 is live!
  var rngMp = initRand(0xCA0583'i64)
  var bigA = newSeq[byte](6144)
  for k in 0 ..< bigA.len: bigA[k] = byte(rngMp.rand(0 .. 255))
  let baseOidA = gitBlobDigestOnly(bigA)
  doAssert store.putBulkOrGitDeltaToHandle("exp/argtree", "data/trace.bin", bigA,
                                           [3'u8, 3'u8, 0'u8, 0'u8, 0'u8], ip2, hlcTick = 300'u64).ok
  let cellsBeforeEdit = store.stats.cellsAppendedToSlabs
  let packBytesBeforeEdit = store.stats.packSlabBytesAppended

  var bigB = newSeq[byte](bigA.len + 5)
  for k in 0 ..< 100: bigB[k] = bigA[k]
  for k in 0 ..< 5: bigB[100 + k] = byte(0xEE)
  for k in 100 ..< bigA.len: bigB[k + 5] = bigA[k]
  let arDeltaB = store.putBulkOrGitDeltaToHandle("exp/argtree", "data/trace.bin", bigB,
                                                 [3'u8, 3'u8, 0'u8, 0'u8, 0'u8], ip2, hlcTick = 301'u64)
  doAssert arDeltaB.ok and arDeltaB.usedGitDelta
  # 5-byte edit on 6 KiB file -> single-packet `uvDeltaPut` of ONLY 3 cells (192 B) and 0 extra pack-slab bytes!
  doAssert store.stats.cellsAppendedToSlabs - cellsBeforeEdit <= 3
  doAssert store.stats.packSlabBytesAppended == packBytesBeforeEdit

  # Run full GC cycle across 3 epochs: base `baseOidA` MUST remain `olcLive` because `bigB`'s delta pins it!
  discard store.sweepGcStage1Tombstone()
  store.advanceEpoch()
  store.advanceEpoch()
  discard store.sweepGcStage2Reclaim()
  doAssert store.packBlobs[baseOidA].lifecycle == olcLive

  # On-demand Git `tree` edge materialization matches canonical nested Git trees bit-for-bit!
  var expectedFlat = initTable[string, seq[byte]]()
  expectedFlat["cfg/lr.txt"] = files[0][1]
  expectedFlat["cfg/opt/beta.txt"] = files[1][1]
  expectedFlat["src/kernel.nim"] = files[2][1]
  expectedFlat["mirror/kernel.nim"] = files[2][1]
  expectedFlat["data/trace.bin"] = bigB
  let refGit = materializeGitTreeFromEntries(expectedFlat)
  let edgeGit = materializeGitTreeForHandle(store, "exp/argtree")
  doAssert edgeGit.rootTreeDigest == refGit.rootTreeDigest

proc testColdAuditRegressions() =
  echo "[Suite 8] Security & edge regressions (Mode 0 ExtRef prefix, cache-poison, olcReclaimed slab, bulk reducers, self-curry)..."
  let ipA = deriveOverlayIpv6(toBytes("node-a"))
  let ipB = deriveOverlayIpv6(toBytes("node-b"))
  let coords: ArgTreeCoords5 = [2'u8, 4'u8, 6'u8, 8'u8, 10'u8]

  let validMulti = encodeSinglePacketCommit(uvPut, 55'u32, filledBytes(60, 0x7A'u8), ipA, coords)
  var forgedExt = validMulti[0]
  let curT0 = int(cellTheta0(forgedExt))
  shiftPairThetaInPlace(forgedExt, 0, int(ThetaHeadExternalRef) - curT0)
  doAssert canonicalC(forgedExt) == canonicalC(validMulti[0])
  doAssert not inspectCell(forgedExt).integrityOk

  let store = newRoCaosStore(graceEpochs = 1, ringKind = rmkCunningham65521)
  discard store.registerHandle("sec/test", mrArgTreeCurry, ownerAcl = 55'u32)
  let realTarget = filledBytes(32, 0x99'u8)
  let detachedExt = makeHeadCell(uvPut, 55'u32, 0, 32'u16, realTarget, ipA, coords, externalRef = true)
  doAssert verifyHeadExternalCell(detachedExt, 32'u16, realTarget)
  doAssert not verifyHeadExternalCell(detachedExt, 32'u16, filledBytes(32, 0x11'u8))
  let detachedScan = scanAndUnpackCells([detachedExt])
  doAssert detachedScan.commits.len == 1 and (not detachedScan.commits[0].commitVerified)
  let rejExt = store.applyCommitToHandle("sec/test", detachedScan.commits[0], path = "poison.ref")
  doAssert not rejExt.ok
  doAssert canonicalC(detachedExt) notin store.objects

  let ephemeral = encodeSinglePacketCommit(uvPut, 55'u32, filledBytes(30, 0x55'u8),
                                           ipA, coords, preferArgTreeInline = true)
  doAssert ephemeral.len == 2
  let ephCm = scanAndUnpackCells(ephemeral).commits[0]
  let ephC = ephCm.headInfo.c
  doAssert store.applyCommitToHandle("sec/test", ephCm, path = "eph.bin").ok
  doAssert store.deleteHandleEntry("sec/test", "eph.bin")
  doAssert store.sweepGcStage1Tombstone() >= 1
  store.advanceEpoch()
  doAssert store.sweepGcStage2Reclaim() >= 1
  doAssert store.objects[ephC].lifecycle == olcReclaimed

  let slabsBeforeReinsert = store.stats.cellsAppendedToSlabs
  let reinsertRes = store.applyCommitToHandle("sec/test", ephCm, path = "eph_reborn.bin")
  doAssert reinsertRes.ok and (not reinsertRes.dedupHit)
  doAssert store.stats.cellsAppendedToSlabs == slabsBeforeReinsert + ephemeral.len

  discard store.registerHandle("sec/overlay", mrArgTreeCurry, ownerAcl = 55'u32)
  let ovCells = encodeSinglePacketCommit(uvCurry, 55'u32, filledBytes(30, 0x33'u8),
                                         ipB, [1'u8, 0'u8, 0'u8, 0'u8, 0'u8], preferArgTreeInline = true)
  doAssert store.applyCommitToHandle("sec/overlay", scanAndUnpackCells(ovCells).commits[0], path = "ov30.bin").ok
  let selfCurried = store.curryArgTreeHandles("sec/test", "sec/test", "sec/overlay",
                                              mountPrefix = "mounted", mountLevel = 1, shiftOffset = 7)
  doAssert "mounted/ov30.bin" in selfCurried.entries

  # Bulk + Git-delta writes enforce `mrStrict3Way` (emitting Mode 4 conflict without polluting objects) & cross-phase dedup!
  discard store.registerHandle("mp/3way", mrStrict3Way, ownerAcl = 55'u32)
  var rng = initRand(98765'i64)
  var mpPay1 = newSeq[byte](2048)
  var mpPay2 = newSeq[byte](2048)
  for i in 0 ..< 2048:
    mpPay1[i] = byte(rng.rand(0 .. 255))
    mpPay2[i] = byte(rng.rand(0 .. 255))
  doAssert store.putBulkOrGitDeltaToHandle("mp/3way", "big.dat", mpPay1, coords, ipB).ok
  let objsBeforeConflict = store.objects.len
  let rConflict = store.putBulkOrGitDeltaToHandle("mp/3way", "big.dat", mpPay2, coords, ipB)
  doAssert (not rConflict.ok) and rConflict.conflictEmitted
  doAssert store.objects.len == objsBeforeConflict

  let altCoords: ArgTreeCoords5 = [7'u8, 8'u8, 9'u8, 10'u8, 11'u8]
  let rMirrorA = store.putBulkOrGitDeltaToHandle("sec/test", "mirror_a.dat", mpPay1, coords, ipA)
  let rMirrorB = store.putBulkOrGitDeltaToHandle("sec/test", "mirror_b.dat", mpPay1, altCoords, ipB)
  doAssert rMirrorA.ok and rMirrorB.ok and rMirrorB.dedupHit
  doAssert canonicalC(rMirrorA.appliedCell) == canonicalC(rMirrorB.appliedCell)
  doAssert rMirrorA.appliedCell != rMirrorB.appliedCell

  let hLww = store.registerHandle("reg/lww", mrLwwRegister, ownerAcl = 55'u32)
  let lwwCm = scanAndUnpackCells([makeWideInlineCell(uvPut, 55'u32, toBytes("v1"))]).commits[0]
  doAssert store.applyCommitToHandle("reg/lww", lwwCm, path = "/", hlcTick = 10'u64).ok
  let opsAfterFirst = hLww.liquidOpsSinceSeal
  doAssert store.applyCommitToHandle("reg/lww", lwwCm, path = "/", hlcTick = 10'u64).ok
  doAssert hLww.liquidOpsSinceSeal == opsAfterFirst

  discard store.registerHandle("log/only", mrAppendLog, ownerAcl = 55'u32)
  doAssert store.applyCommitToHandle("log/only", lwwCm, hlcTick = 1'u64).ok
  doAssert not store.deleteHandleEntry("log/only", "log:0")

  doAssert addModP64(Prime64Sl2 + 10'u64, Prime64Sl2 + 20'u64) == 30'u64
  doAssert negModP64(Prime64Sl2) == 0'u64

  # 7. Reject non-Mode-0 `uvDeltaPut` cells, self-referential `uvDeltaPut` deltas, AND verify
  #    backing cell-slab carrier pinning across `V1 <- V2 (storedInCellSlabs) <- V3` GC cycles!
  let badInlineDelta = makeWideInlineCell(uvDeltaPut, 55'u32, toBytes("not-a-mode0-delta"))
  let badInlineCm = scanAndUnpackCells([badInlineDelta]).commits[0]
  doAssert not store.applyCommitToHandle("reg/lww", badInlineCm, path = "/", hlcTick = 99'u64).ok

  let cellBaseV1 = filledBytes(200, 0x31'u8) ## <= 864 B => storedInCellSlabs = true!
  let rCellV1 = store.putBulkOrGitDeltaToHandle("sec/test", "chain_cell.bin", cellBaseV1, coords, ipA, hlcTick = 500'u64)
  doAssert rCellV1.ok and (not rCellV1.usedGitDelta)
  let cCellV1 = canonicalC(rCellV1.appliedCell)
  let oidCellV1 = gitBlobDigestOnly(cellBaseV1)

  # Self-delta `oidCellV1 -> oidCellV1` sent explicitly over wire MUST be rejected!
  let selfDelta = createGitDelta(cellBaseV1, cellBaseV1)
  let selfDeltaCells = encodeGitRefDeltaCommit(55'u32, oidCellV1, selfDelta, ipA, coords)
  doAssert not store.applyCommitToHandle("sec/test", scanAndUnpackCells(selfDeltaCells).commits[0],
                                         path = "chain_cell.bin", hlcTick = 501'u64).ok

  # Chained single-packet edits `V1 (200B cell-slab) <- V2 (uvDeltaPut) <- V3 (uvDeltaPut)`:
  var cellV2 = cellBaseV1; cellV2.add(toBytes("_EDIT_V2"))
  let rCellV2 = store.putBulkOrGitDeltaToHandle("sec/test", "chain_cell.bin", cellV2, coords, ipA, hlcTick = 502'u64)
  doAssert rCellV2.ok and rCellV2.usedGitDelta
  let cCellV2 = canonicalC(rCellV2.appliedCell)

  var cellV3 = cellV2; cellV3.add(toBytes("_EDIT_V3"))
  let rCellV3 = store.putBulkOrGitDeltaToHandle("sec/test", "chain_cell.bin", cellV3, coords, ipA, hlcTick = 503'u64)
  doAssert rCellV3.ok and rCellV3.usedGitDelta

  # Run full 2-stage GC: BOTH backing cell-slab carriers `cCellV1` and `cCellV2` MUST stay `olcLive` while `V3` is live!
  discard store.sweepGcStage1Tombstone()
  store.advanceEpoch()
  store.advanceEpoch()
  discard store.sweepGcStage2Reclaim()
  doAssert store.objects[cCellV1].lifecycle == olcLive and store.objects[cCellV1].rawCells.len > 0
  doAssert store.objects[cCellV2].lifecycle == olcLive and store.objects[cCellV2].rawCells.len > 0

  # 8. Cross-tier dedup promotion (`uvDeltaPut` cell-slab V1 -> `Mode 0 ExtRef` bulk V1 -> delete a.bin -> GC -> edit b.bin):
  var bulkV0 = newSeq[byte](6000)
  for i in 0 ..< bulkV0.len: bulkV0[i] = byte(rng.rand(0 .. 255))
  var bulkV1 = bulkV0; bulkV1.add(toBytes("CROSS_TIER_5"))
  var bulkV2 = bulkV1; bulkV2.add(toBytes("_NEXT_EDIT"))
  doAssert store.putBulkOrGitDeltaToHandle("sec/test", "a_cross.bin", bulkV0, coords, ipA, hlcTick = 600'u64).ok
  let rCrossA1 = store.putBulkOrGitDeltaToHandle("sec/test", "a_cross.bin", bulkV1, coords, ipA, hlcTick = 601'u64)
  doAssert rCrossA1.ok and rCrossA1.usedGitDelta
  # Write identical >864B `bulkV1` to fresh path `"b_cross.bin"` (no base -> Mode 0 ExtRef promotes `bulkV1` into pack-delta slab!)
  let rCrossB1 = store.putBulkOrGitDeltaToHandle("sec/test", "b_cross.bin", bulkV1, coords, ipB, hlcTick = 602'u64)
  doAssert rCrossB1.ok and (not rCrossB1.usedGitDelta) and rCrossB1.dedupHit
  doAssert store.deleteHandleEntry("sec/test", "a_cross.bin")
  discard store.sweepGcStage1Tombstone()
  store.advanceEpoch()
  store.advanceEpoch()
  discard store.sweepGcStage2Reclaim()
  # Editing `"b_cross.bin"` (`bulkV1 -> bulkV2`) must succeed cleanly without relying on reclaimed `a_cross.bin` cells!
  let rCrossB2 = store.putBulkOrGitDeltaToHandle("sec/test", "b_cross.bin", bulkV2, coords, ipB, hlcTick = 603'u64)
  doAssert rCrossB2.ok and rCrossB2.usedGitDelta

when isMainModule:
  testAlphabetAndRotors()
  testAll0xFFBoundaries()
  testRotaryRehomingCurryingAndAdversarialTamper()
  testIfItFitsItSitsAndCorruptionResync()
  testStandardGitPackDeltaAndLiveGitIndexPackInterop()
  testSl2NonCommutativeAstSplicing()
  testStoreLiquidToSealedMergesGcAndGitEdge()
  testColdAuditRegressions()
  echo "ALL 8 ROCAOS + STANDARD GIT PACK-DELTA TEST SUITES PASSED CLEANLY."

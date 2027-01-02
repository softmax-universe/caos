## Atomic write batches and Git Pack v2 ingestion (`docs/BATCH_COMMIT_AND_PACK_INGEST.md`), with
## packs written by real `git pack-objects`.

import std/[algorithm, os, osproc, posix, streams, strutils, tables]
import ../src/[rocaos_crypto, rocaos_git_delta, rocaos_deflate, rocaos_store, rocaos_disk, rocaos_reader]

var RLIMIT_FSIZE {.importc, header: "<sys/resource.h>".}: cint

let
  root = "/tmp/rocaos_batch_pack_" & $getCurrentProcessId()
  gitExe = if fileExists("/usr/bin/git"): "/usr/bin/git" else: findExe("git")

proc git(repo: string, args: openArray[string], input = ""): string =
  var all = @["-C", repo, "-c", "user.name=t", "-c", "user.email=t@t", "-c", "gc.auto=0"]
  all.add(args)
  let p = startProcess(gitExe, args = all, options = {})
  p.inputStream.write(input)
  p.inputStream.close()
  result = p.outputStream.readAll()
  let code = p.waitForExit()
  doAssert code == 0, "git " & args.join(" ") & ": " & p.errorStream.readAll()
  p.close()

proc bytes(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  if s.len > 0: copyMem(addr result[0], unsafeAddr s[0], s.len)

proc keyOf(hex: string): Digest256 =
  if hex.len == 40:
    var short: Digest160
    doAssert parseHexDigest160(hex, short)
    widenOid160(short)
  else:
    var full: Digest256
    doAssert parseHexDigest256(hex, full)
    full

proc dirImage(dir: string): seq[(string, string)] =
  ## Every file of the store, byte for byte.
  for kind, path in walkDir(dir):
    if kind == pcFile: result.add((extractFilename(path), readFile(path)))
  result.sort()

proc ids(ds: RoCaosDiskStore): int = ds.store.gitObjects256.len

proc makeRepo(name, format: string): string =
  result = root / name
  createDir(result)
  discard git(result, ["init", "-q", "--object-format=" & format])

proc commit(repo: string, step: int) =
  # Large similar files, so that `pack-objects` writes deltas.
  var text = ""
  for i in 0 ..< 300:
    text.add("line " & $i & (if i == step * 7: " changed in step " & $step else: "") & "\n")
  createDir(repo / "dir")
  writeFile(repo / "big.txt", text)
  writeFile(repo / "dir" / "other.txt", text & "tail " & $step & "\n")
  discard git(repo, ["add", "-A"])
  discard git(repo, ["commit", "-q", "-m", "step " & $step])

proc objectIds(repo: string, revs: openArray[string]): seq[string] =
  for line in git(repo, @["rev-list", "--objects"] & @revs).splitLines():
    if line.len > 0: result.add(line.split(' ')[0])

proc body(repo, hex: string): tuple[kind: string, content: string] =
  let kind = git(repo, ["cat-file", "-t", hex]).strip()
  (kind, git(repo, ["cat-file", kind, hex]))

proc verifyObjects(ds: RoCaosDiskStore, repo: string, oids: seq[string]) =
  for hex in oids:
    let want = body(repo, hex)
    let got = ds.store.getGitObject256InMemory(keyOf(hex), countTouch = false)
    doAssert got.ok, "missing " & hex
    doAssert gitKindString(got.kind) == want.kind and got.content == bytes(want.content), hex

proc ingest(ds: RoCaosDiskStore, format: string, pack: openArray[byte]): PackIngestResult =
  if format == "sha1": ds.ingestGitPackSha1(pack) else: ds.ingestGitPackSha256(pack)

proc packObjects(repo: string, args: openArray[string], input = ""): seq[byte] =
  bytes(git(repo, @["pack-objects", "-q", "--stdout"] & @args, input))

proc entryCodes(pack: openArray[byte], idLen: int): set[uint8] =
  ## The object types of the entries of a pack.
  var pos = 12
  var count = 0
  for i in 8 ..< 12: count = count * 256 + int(pack[i])
  for _ in 0 ..< count:
    var c = pack[pos]
    inc pos
    let code = (c shr 4) and 7
    while (c and 0x80) != 0:
      c = pack[pos]
      inc pos
    result.incl(code)
    if code == GitObjOfsDelta:
      var rel: int
      doAssert readGitOfsDeltaOffset(pack, pos, rel)
    elif code == GitObjRefDelta:
      pos += idLen
    var data: seq[byte]
    var used = 0
    doAssert zlibDecompressPrefix(pack.toOpenArray(pos, pack.high), 1 shl 24, data, used)
    pos += used

proc realPacks(format: string) =
  let repo = makeRepo("src_" & format, format)
  for step in 1 .. 4: commit(repo, step)
  discard git(repo, ["tag", "-a", "-m", "release", "v1", "HEAD"])
  let all = objectIds(repo, ["--all"])
  let tagId = git(repo, ["rev-parse", "v1"]).strip()

  # OFS_DELTA and intra-pack REF_DELTA, both with git's own delta chains.
  for i, flags in [@["--all", "--delta-base-offset"], @["--all"]]:
    let pack = packObjects(repo, flags & @["--revs", "--window=50", "--depth=20"])
    let idLen = if format == "sha1": 20 else: 32
    doAssert (if i == 0: GitObjOfsDelta else: GitObjRefDelta) in entryCodes(pack, idLen)
    let dir = root / (format & "_full" & $i)
    var ds = openRoCaosDiskStore(dir)
    let before = (ds.fsyncCountPack, ds.fsyncCountWal)
    let res = ds.ingest(format, pack)
    doAssert res.status == wbsOk, res.err
    doAssert res.objectCount == all.len and res.tagCount == 1
    doAssert (ds.fsyncCountPack - before[0], ds.fsyncCountWal - before[1]) == (1, 1)
    var stored: seq[string]
    for hex in all:
      if hex != tagId: stored.add(hex)
    ds.verifyObjects(repo, stored)
    ds.verifyFullDiskContents()
    ds.close()
    ds = openRoCaosDiskStore(dir) # byte-0 replay of the batch frame
    ds.verifyObjects(repo, stored)
    ds.verifyFullDiskContents()
    doAssert scrubDir(dir).findings.len == 0
    # Ingesting the same pack again stores nothing new.
    let count = ds.ids
    doAssert ds.ingest(format, pack).status == wbsOk and ds.ids == count
    ds.close()

  # Thin pack: REF_DELTA against objects that only the store has.
  let dir = root / (format & "_thin")
  var ds = openRoCaosDiskStore(dir)
  let base = packObjects(repo, ["--revs"], "HEAD~1\n")
  doAssert ds.ingest(format, base).status == wbsOk
  ds.writeIndexSnapshot()
  let thin = packObjects(repo, ["--revs", "--thin", "--window=50"], "HEAD\n^HEAD~1\n")
  doAssert GitObjRefDelta in entryCodes(thin, if format == "sha1": 20 else: 32)
  let alone = root / (format & "_alone")
  var empty = openRoCaosDiskStore(alone)
  let untouched = dirImage(alone)
  let refused = empty.ingest(format, thin)
  doAssert refused.status == wbsClosure and "delta base" in refused.err, "pack is not thin: " & refused.err
  doAssert dirImage(alone) == untouched and empty.ids == 0
  empty.close()
  let res = ds.ingest(format, thin)
  doAssert res.status == wbsOk, res.err
  ds.close()
  ds = openRoCaosDiskStore(dir) # snapshot plus tail replay
  doAssert ds.lastRecovery.usedIndexSnapshot
  ds.verifyObjects(repo, objectIds(repo, ["HEAD"]))
  ds.verifyFullDiskContents()

  # Damaged streams: nothing changes on disk or in the index.
  let other = makeRepo("other_" & format, format)
  writeFile(other / "new", "not in the store yet\n")
  discard git(other, ["add", "-A"])
  discard git(other, ["commit", "-q", "-m", "other"])
  let fresh = packObjects(other, ["--all", "--revs"])
  let image = dirImage(dir)
  let count = ds.ids
  var flippedTrailer = fresh
  flippedTrailer[^1] = flippedTrailer[^1] xor 1
  var flippedBody = fresh
  flippedBody[20] = flippedBody[20] xor 1
  for bad in [flippedTrailer, flippedBody, fresh[0 ..< fresh.len div 2], fresh[0 ..< 5], @[]]:
    doAssert ds.ingest(format, bad).status == wbsCorruption
    doAssert dirImage(dir) == image and ds.ids == count and not ds.inWriteBatch
  doAssert ds.ingest(format, fresh).status == wbsOk and ds.ids > count
  ds.close()

proc reverseOrderAndMissingChild(format: string) =
  let repo = makeRepo("rev_" & format, format)
  for step in 1 .. 3: commit(repo, step)
  var entries: seq[GitPackInputEntry]
  let all = objectIds(repo, ["HEAD"])
  var blobs: seq[int]
  for hex in all:
    let (kind, content) = body(repo, hex)
    let code = case kind
               of "commit": GitObjCommit
               of "tree": GitObjTree
               else: GitObjBlob
    if kind == "blob": blobs.add(entries.len)
    entries.add(GitPackInputEntry(kind: gpikRawObject, objType: code, rawBody: bytes(content)))
  # Parents before children: newest commit first, blobs last.
  entries.sort(proc(a, b: GitPackInputEntry): int = cmp(a.objType, b.objType))
  proc build(list: seq[GitPackInputEntry]): seq[byte] =
    if format == "sha1": buildGitPackV2Sha1(list) else: buildGitPackV2Sha256(list)
  let dir = root / ("reverse_" & format)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024) # also rolls segments in the batch
  let image = dirImage(dir)
  let missing = ds.ingest(format, build(entries[0 ..< entries.high]))
  doAssert missing.status == wbsClosure and "P2" in missing.err, missing.err
  doAssert dirImage(dir) == image and ds.ids == 0
  let res = ds.ingest(format, build(entries))
  doAssert res.status == wbsOk, res.err
  doAssert ds.activeSegId > 1
  ds.verifyObjects(repo, all)
  ds.verifyFullDiskContents()
  ds.close()
  ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024)
  ds.verifyObjects(repo, all)
  ds.verifyFullDiskContents()
  doAssert scrubDir(dir).findings.len == 0
  ds.close()

proc refDeltaBeforeBase() =
  let base = bytes(repeat("the base blob, long enough to copy from\n", 8))
  let target = base & bytes("and one more line\n")
  let pack = buildGitPackV2Sha256([
    GitPackInputEntry(kind: gpikRefDelta, baseOid: gitObjectKey("blob", base, false).digest,
                      refDeltaBytes: createGitDelta(base, target)),
    GitPackInputEntry(kind: gpikRawObject, objType: GitObjBlob, rawBody: base)])
  var ds = openRoCaosDiskStore(root / "ref_first")
  let res = ds.ingestGitPackSha256(pack)
  doAssert res.status == wbsOk, res.err
  doAssert ds.store.getGitObject256InMemory(gitObjectKey("blob", target, false).digest).content == target
  ds.close()

proc commitBody(tree: string, parents: seq[string] = @[]): seq[byte] =
  var s = "tree " & tree & "\n"
  for p in parents: s.add("parent " & p & "\n")
  bytes(s & "author a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n")

proc treeBody(name: string, oid: Digest256): seq[byte] =
  result = bytes("100644 " & name & "\0")
  for b in oid: result.add(b)

proc noise(seed, len: int): seq[byte] =
  var x = uint64(seed) * 0x9E3779B97F4A7C15'u64 or 1
  for i in 0 ..< len:
    x = x xor (x shl 13); x = x xor (x shr 7); x = x xor (x shl 17)
    result.add(byte(x and 255))

type Graph = tuple[blob, tree, commit: Digest256, bodies: array[3, seq[byte]]]

proc graph(seed: int): Graph =
  let blob = noise(seed, 700)
  result.blob = gitObjectKey("blob", blob, false).digest
  let tree = treeBody("f", result.blob)
  result.tree = gitObjectKey("tree", tree, false).digest
  let c = commitBody(oidHex(result.tree))
  result.commit = gitObjectKey("commit", c, false).digest
  result.bodies = [blob, tree, c]

proc postReversed(ds: RoCaosDiskStore, g: Graph) =
  doAssert ds.postGitObject256(gokCommit, g.bodies[2]).ok
  doAssert ds.postGitObject256(gokTree, g.bodies[1]).ok
  doAssert ds.postGitObject256(gokBlob, g.bodies[0]).ok

proc has(ds: RoCaosDiskStore, g: Graph): int =
  for oid in [g.blob, g.tree, g.commit]:
    if oid in ds.store.gitObjects256: inc result

proc stagedPack(format: string) =
  ## A pack staged into a batch commits with the batch's refs; a bad pack rolls it all back.
  let repo = root / ("src_" & format)
  let head = git(repo, ["rev-parse", "HEAD"]).strip()
  let pack = packObjects(repo, ["--all", "--revs"])
  proc stagePack(ds: RoCaosDiskStore, data: openArray[byte]): PackIngestResult =
    if format == "sha1": ds.batchIngestGitPackSha1(data) else: ds.batchIngestGitPackSha256(data)
  proc setHead(ds: RoCaosDiskStore): WriteBatchStatus =
    if format == "sha1":
      ds.batchCasRef160("refs/heads/main", narrowOid160(keyOf(head)), checkExpectedOld = true).status
    else:
      ds.batchCasRef256("refs/heads/main", keyOf(head), checkExpectedOld = true).status
  var ds = openRoCaosDiskStore(root / (format & "_staged"))
  doAssert ds.stagePack(pack).status == wbsNoBatch
  var damaged = pack
  damaged[^1] = damaged[^1] xor 1'u8
  doAssert ds.beginWriteBatch()
  doAssert ds.setHead() == wbsOk
  doAssert ds.stagePack(damaged).status == wbsCorruption
  doAssert ds.commitWriteBatch().status == wbsCorruption
  doAssert ds.ids == 0 and ds.gitRefSnapshot().len == 0
  doAssert ds.beginWriteBatch()
  let res = ds.stagePack(pack)
  doAssert res.status == wbsOk and res.objectCount > 0, res.err
  doAssert ds.setHead() == wbsOk
  doAssert ds.ids == 0
  doAssert ds.commitWriteBatch().status == wbsOk
  doAssert ds.ids > 0 and ds.gitRefSnapshot().len == 1
  ds.verifyFullDiskContents()
  ds.close()

proc batches() =
  let dir = root / "batch"
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024, syncEveryCommit = false)
  let first = graph(1)
  doAssert ds.commitWriteBatch().status == wbsNoBatch and not ds.abortWriteBatch()
  doAssert ds.beginWriteBatch() and not ds.beginWriteBatch()
  var image = dirImage(dir)
  ds.postReversed(first)
  let reader = openSnapshotReader(ds)
  doAssert ds.has(first) == 0 and reader.headObject(first.blob) == gosMissing
  doAssert ds.abortWriteBatch()
  doAssert ds.has(first) == 0 and dirImage(dir) == image

  # A missing child, and a refused post, each leave nothing behind.
  doAssert ds.beginWriteBatch()
  doAssert ds.postGitObject256(gokCommit, first.bodies[2]).ok
  doAssert ds.postGitObject256(gokTree, first.bodies[1]).ok
  doAssert ds.commitWriteBatch().status == wbsClosure
  doAssert ds.has(first) == 0 and dirImage(dir) == image and not ds.inWriteBatch
  doAssert ds.beginWriteBatch()
  doAssert ds.postGitObject256(gokBlob, first.bodies[0]).ok
  doAssert not ds.postGitObject256(gokTree, bytes("junk")).ok
  doAssert not ds.postGitObject256(gokBlob, noise(2, 9)).ok
  doAssert ds.commitWriteBatch().status == wbsInvalid
  doAssert ds.has(first) == 0 and dirImage(dir) == image

  doAssert ds.beginWriteBatch()
  ds.postReversed(first)
  doAssert ds.commitWriteBatch().status == wbsOk
  doAssert ds.has(first) == 3 and reader.headObject(first.commit) == gosMissing
  reader.close()

  # A write that fails half way (file size limit) is cut back, and the store goes on.
  let big = graph(3)
  let small = graph(4)
  signal(SIGXFSZ, SIG_IGN)
  var old, limit: RLimit
  doAssert getrlimit(RLIMIT_FSIZE, old) == 0
  image = dirImage(dir)
  var largest = 0
  for (name, content) in image: largest = max(largest, content.len)
  limit = old
  limit.rlim_cur = largest + 300 # the slab data or the WAL frame no longer fits
  doAssert ds.beginWriteBatch()
  for seed in 100 ..< 108: doAssert ds.postGitObject256(gokBlob, noise(seed, 700)).ok
  ds.postReversed(big)
  doAssert setrlimit(RLIMIT_FSIZE, limit) == 0
  var failed = false
  try: discard ds.commitWriteBatch()
  except CatchableError: failed = true
  doAssert setrlimit(RLIMIT_FSIZE, old) == 0
  doAssert failed and ds.has(big) == 0 and dirImage(dir) == image
  doAssert ds.beginWriteBatch()
  ds.postReversed(small)
  doAssert ds.commitWriteBatch().status == wbsOk

  # Revival by a batch survives replay.
  discard ds.sweepGcStage1Tombstone()
  doAssert ds.beginWriteBatch()
  ds.postReversed(first)
  doAssert ds.commitWriteBatch().status == wbsOk
  ds.verifyFullDiskContents()
  ds.close()
  ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024)
  for oid in [first.blob, first.tree, first.commit]:
    doAssert ds.store.gitObjects256[oid].lifecycle == olcLive
  doAssert ds.has(small) == 3 and ds.has(big) == 0
  ds.verifyFullDiskContents()
  ds.close()

proc tornBatchFrame(segmentBytes: int64) =
  ## A power cut inside the batch frame: no member of the batch is there afterwards.
  let dir = root / ("torn" & $segmentBytes)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = segmentBytes)
  let kept = graph(10)
  let lost = [graph(11), graph(12), graph(13)]
  doAssert ds.beginWriteBatch()
  ds.postReversed(kept)
  doAssert ds.commitWriteBatch().status == wbsOk
  doAssert ds.beginWriteBatch()
  for g in lost: ds.postReversed(g)
  doAssert ds.commitWriteBatch().status == wbsOk
  let wal = ds.walPath
  ds.close()
  let whole = readFile(wal)
  writeFile(wal, whole[0 ..< whole.len - 5])
  ds = openRoCaosDiskStore(dir, maxSegmentBytes = segmentBytes)
  doAssert ds.has(kept) == 3
  for g in lost: doAssert ds.has(g) == 0
  ds.verifyFullDiskContents()
  doAssert ds.beginWriteBatch()
  ds.postReversed(lost[0])
  doAssert ds.commitWriteBatch().status == wbsOk
  ds.close()
  ds = openRoCaosDiskStore(dir, maxSegmentBytes = segmentBytes)
  doAssert ds.has(kept) == 3 and ds.has(lost[0]) == 3
  ds.verifyFullDiskContents()
  ds.close()

proc postCommitFault(point: FaultPoint) =
  ## A failure after the batch frame is durable: never reported as a rollback, and reopening the
  ## store finds the whole batch.
  let dir = root / ("fault_" & $point)
  let periodic = if point == fpSnapshotWrite: 1 else: 0
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024, syncEveryCommit = false,
                               snapshotEveryWalFrames = periodic)
  let kept = graph(20)
  let batch = [graph(21), graph(22)]
  doAssert ds.beginWriteBatch()
  ds.postReversed(kept)
  doAssert ds.commitWriteBatch().status == wbsOk
  ds.advanceEpoch() # posting `kept` again now leaves touches for the post-commit flush
  ds.syncOrdered()
  doAssert ds.beginWriteBatch()
  ds.postReversed(kept)
  for g in batch: ds.postReversed(g)
  doAssert ds.batchCasRef256("refs/heads/batch", batch[1].commit).status == wbsOk
  ds.injectFault = point
  var poisoned, postCommit = false
  try: discard ds.commitWriteBatch()
  except RoCaosPoisonedError: poisoned = true
  except RoCaosPostCommitError: postCommit = true
  doAssert ds.injectFault == fpNone, "fault not reached: " & $point
  doAssert poisoned == (point == fpApplyBatch) and postCommit != poisoned, $point
  doAssert ds.poisoned == poisoned

  template refused(op: untyped) =
    doAssertRaises(RoCaosPoisonedError):
      op
  if poisoned:
    refused: discard ds.beginWriteBatch()
    refused: discard ds.commitWriteBatch()
    refused: discard ds.postGitObject256(gokBlob, noise(23, 9))
    refused: discard ds.getGitObject256(kept.blob)
    refused: discard ds.headGitObject256(kept.blob)
    refused: discard ds.getGitRef256("refs/heads/main")
    refused: discard ds.pinGitRef256("refs/heads/main", kept.commit)
    refused: discard openSnapshotReader(ds)
    refused: ds.advanceEpoch()
    refused: ds.syncOrdered()
    refused: ds.writeIndexSnapshot()
    let image = dirImage(dir)
    ds.close(writeSnapshot = true)
    doAssert dirImage(dir) == image and not fileExists(dir / "index.snap")
  else:
    for g in batch: doAssert ds.has(g) == 3
    ds.syncOrdered() # the handle stays usable, and the maintenance can be retried
    ds.writeIndexSnapshot()
    ds.verifyFullDiskContents()
    ds.close()

  ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024)
  doAssert not ds.poisoned
  doAssert ds.getGitRef256("refs/heads/batch").oid256 == batch[1].commit, $point
  for g in [kept, batch[0], batch[1]]:
    for i, oid in [g.blob, g.tree, g.commit]:
      let got = ds.store.getGitObject256InMemory(oid, countTouch = false)
      doAssert got.ok and got.content == g.bodies[i], $point
  ds.verifyFullDiskContents()
  doAssert scrubDir(dir).findings.len == 0
  ds.close()

removeDir(root)
createDir(root)
try:
  for format in ["sha1", "sha256"]:
    realPacks(format)
    reverseOrderAndMissingChild(format)
    stagedPack(format)
  refDeltaBeforeBase()
  batches()
  tornBatchFrame(DefaultMaxSegmentBytes)
  tornBatchFrame(1024)
  for point in [fpApplyBatch, fpRidxSeal, fpPostCommitSync, fpSnapshotWrite]:
    postCommitFault(point)
  echo "  -> test_rocaos_batch_pack PASS"
finally:
  removeDir(root)

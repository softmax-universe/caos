## Wave 2.4: horizon-bounded commit GC on deep `commit -> parent` chains
## (`docs/HORIZON_COMMIT_GC.md`). Build with `--threads:on --mm:atomicArc -d:useMalloc`.

import std/[algorithm, os, osproc, strutils, tables]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

const
  Steps = 500
  Horizon = 8
  Head = "refs/cogora/paths/agent/@head"

proc bytes(s: string): seq[byte] =
  for c in s: result.add(byte(ord(c)))

proc text(b: openArray[byte]): string =
  for x in b: result.add(char(x))

proc post(ds: RoCaosDiskStore, kind: GitObjectKind, body: seq[byte]): Digest256 =
  let r = ds.postGitObject256(kind, body)
  doAssert r.ok, r.err
  r.oid256

proc blob(ds: RoCaosDiskStore, s: string): Digest256 = ds.post(gokBlob, bytes(s))

proc tree(ds: RoCaosDiskStore, entries: openArray[(string, string, Digest256)]): Digest256 =
  var sorted = @entries
  sorted.sort(proc(a, b: (string, string, Digest256)): int =
    gitTreeEntryCmp(a[0], a[1], b[0], b[1]))
  var es: seq[GitTreeEntry]
  for (mode, name, oid) in sorted:
    es.add(GitTreeEntry(mode: mode, name: name, childOid: oid))
  ds.post(gokTree, serializeTreeRecipe(es, false))

proc commitBody(root: Digest256, parents: seq[Digest256], msg: string): seq[byte] =
  var s = "tree " & oidHex(root) & "\n"
  for p in parents: s.add("parent " & oidHex(p) & "\n")
  s.add("author A <a@b> 1735000000 +0000\ncommitter A <a@b> 1735000000 +0000\n\n" & msg & "\n")
  bytes(s)

proc noise(seed, len: int): string =
  ## Printable filler that neither zlib nor the delta encoder can collapse across steps.
  var i = 0
  while result.len < len:
    result.add(digestToHex(sha256String($seed & ":" & $i)))
    inc i
  result.setLen(len)

proc live(ds: RoCaosDiskStore, oid: Digest256): bool = ds.getGitObject256(oid, countTouch = false).ok

proc content(ds: RoCaosDiskStore, oid: Digest256): seq[byte] =
  let got = ds.getGitObject256(oid, countTouch = false)
  doAssert got.ok, "not live: " & oidHex(oid)
  got.content

type Step = object
  commit, root, src, deep, cfg, blobA, blobB, blobC: Digest256

proc makeStep(ds: RoCaosDiskStore, i: int, parent: seq[Digest256], sub: Digest256): Step =
  result.blobA = ds.blob("main " & $i & "\n" & noise(i, 600))
  result.blobB = ds.blob("deep " & $i & "\n" & noise(i + 100_000, 300))
  result.blobC = ds.blob("step=" & $i & "\n")
  result.deep = ds.tree([("100644", "b.txt", result.blobB)])
  result.src = ds.tree([("40000", "deep", result.deep), ("100644", "a.txt", result.blobA)])
  result.cfg = ds.tree([("100644", "c.txt", result.blobC)])
  result.root = ds.tree([("40000", "cfg", result.cfg), ("40000", "src", result.src),
                         ("160000", "vendor", sub)])
  result.commit = ds.post(gokCommit, commitBody(result.root, parent, "step " & $i))

proc checkStep(ds: RoCaosDiskStore, s: Step) =
  for oid in [s.commit, s.root, s.src, s.deep, s.cfg, s.blobA, s.blobB, s.blobC]:
    discard ds.content(oid)

proc gcCycle(ds: RoCaosDiskStore) =
  ds.advanceEpoch()
  discard ds.sweepGcStage1Tombstone()
  discard ds.sweepGcStage2Reclaim()

proc shallowBoundaries(ds: RoCaosDiskStore, roots: seq[Digest256]): seq[string] =
  ## Commits an export stops at: what Git records in `.git/shallow`.
  var stack = roots
  var seen: Table[Digest256, bool]
  while stack.len > 0:
    let oid = stack.pop()
    if oid in seen: continue
    seen[oid] = true
    let rec = ds.store.gitObjects256[oid]
    if rec.kind != gokCommit: continue
    for p in rec.commitParents:
      if ds.store.followsParent(p): stack.add(p)
      else: result.add(oidHex(oid))

proc git(args: string): string =
  let (o, rc) = execCmdEx("/usr/bin/git " & args)
  doAssert rc == 0, "git " & args & ": " & o
  o

proc checkWithGit(ds: RoCaosDiskStore, roots: seq[Digest256], dir: string) =
  removeDir(dir)
  discard git("init -q --bare --object-format=sha256 " & quoteShell(dir))
  let boundaries = ds.shallowBoundaries(roots)
  doAssert boundaries.len > 0, "expected a shallow export"
  writeFile(dir / "shallow", boundaries.join("\n") & "\n")
  let pack = dir / "history.pack"
  writeFile(pack, text(ds.store.exportGitObjectsClosureAsPackV2(roots)))
  discard git("--git-dir=" & quoteShell(dir) & " index-pack --strict --stdin < " & quoteShell(pack))
  for i, r in roots:
    discard git("--git-dir=" & quoteShell(dir) & " update-ref refs/heads/r" & $i & " " & oidHex(r))
  discard git("--git-dir=" & quoteShell(dir) & " fsck --full")

var readerFailures: int

proc readLoop(arg: tuple[r: RoCaosSnapshotReader, oids: ptr seq[Digest256]]) {.thread.} =
  {.cast(gcsafe).}:
    for _ in 0 ..< 40:
      for oid in arg.oids[]:
        var kind: GitObjectKind
        var raw: seq[byte]
        let got = arg.r.readObject(oid, kind, raw)
        if not (got.live and got.ok):
          atomicInc(readerFailures)

type Run = object
  usage: seq[tuple[step: int, physical, snap: int64, objects: int]]

proc runLoop(dir: string, horizon: int): Run =
  var ds = openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 16 * 1024,
                               maxWalSegmentBytes = 16 * 1024, syncEveryCommit = false)
  ds.setCommitHorizon(horizon)

  # A submodule commit that only the `160000` entries of later steps keep alive.
  let subBlob = ds.blob("vendored\n")
  let subTree = ds.tree([("100644", "v.txt", subBlob)])
  let sub = ds.post(gokCommit, commitBody(subTree, @[], "submodule"))

  # A mounted child workspace.
  let mounted = ds.blob("mounted child leaf\n" & noise(7, 200))
  doAssert ds.createWorkspace("child", false).status == wosOk
  doAssert ds.putWorkspaceLeaf("child", "lib/x", "100644", mounted).status == wosOk
  doAssert ds.createWorkspace("app", false).status == wosOk
  doAssert ds.mountWorkspaceSubhandle("app", "vendor", "child").status == wosOk

  var steps: seq[Step]
  var reader: RoCaosSnapshotReader
  var readerOids: seq[Digest256]
  var threads: array[2, Thread[tuple[r: RoCaosSnapshotReader, oids: ptr seq[Digest256]]]]
  var readersRunning = false
  for i in 0 ..< Steps:
    let parent = if i == 0: newSeq[Digest256]() else: @[steps[i - 1].commit]
    steps.add(ds.makeStep(i, parent, sub))
    doAssert ds.pinGitRef256(Head, steps[i].commit)
    if i == 100: doAssert ds.pinGitRef256("refs/tags/ck100", steps[i].commit)
    if i == 200: doAssert ds.pinGitRef256("refs/rocaos/pin200", steps[i].commit)
    ds.gcCycle()
    if i mod 20 == 19:
      discard ds.compactSparseSegments(0.6)
      ds.writeIndexSnapshot()
    if i mod 50 == 49:
      let u = measureDirPhysicalDisk(dir)
      result.usage.add((i + 1, u.physicalBytes, getFileSize(dir / "index.snap").int64,
                        ds.store.gitObjects256.len))
    if horizon > 0 and i == 250:
      # Readers opened now keep their view while the writer prunes everything they see.
      ds.syncOrdered()
      reader = openSnapshotReader(ds)
      for k in i - Horizon .. i:
        readerOids.add([steps[k].commit, steps[k].root, steps[k].deep, steps[k].blobA])
      readerOids.add([mounted, sub, steps[100].commit])
      for t in threads.mitems: createThread(t, readLoop, (reader, addr readerOids))
      readersRunning = true
  if readersRunning:
    joinThreads(threads)
    doAssert readerFailures == 0, $readerFailures & " reader failures"
    reader.close()

  proc verify(ds: RoCaosDiskStore) =
    for k in Steps - 1 - Horizon ..< Steps: ds.checkStep(steps[k])
    ds.checkStep(steps[100])
    ds.checkStep(steps[200])
    for oid in [sub, subTree, subBlob, mounted]: discard ds.content(oid)
    if horizon > 0:
      doAssert ds.store.commitHorizonDepth == horizon
      for k in [0, 99, 101, 199, 201, 300, Steps - 2 - Horizon]:
        doAssert not ds.live(steps[k].commit), "step " & $k & " survived"
        doAssert not ds.live(steps[k].blobA), "blob of step " & $k & " survived"
    else:
      ds.checkStep(steps[0])
    ds.verifyFullDiskContents()

  ds.verify()
  ds.close()
  ds = openRoCaosDiskStore(dir, syncEveryCommit = false)  # WAL tail replay over the snapshot
  ds.verify()
  ds.writeIndexSnapshot()
  ds.close()
  ds = openRoCaosDiskStore(dir)
  doAssert ds.lastRecovery.usedIndexSnapshot
  ds.verify()
  if horizon > 0:
    ds.checkWithGit(@[steps[^1].commit, steps[100].commit, steps[200].commit], dir & ".git")
    removeDir(dir & ".git")
  ds.close()

proc testLoop(base: string) =
  let bounded = runLoop(base / "bounded", Horizon)
  let unbounded = runLoop(base / "unbounded", 0)
  echo "  steps | horizon=8: disk B, index.snap B, objects | unlimited: disk B, index.snap B, objects"
  for i, u in bounded.usage:
    let v = unbounded.usage[i]
    echo "  ", align($u.step, 5), " | ", align($u.physical, 8), " ", align($u.snap, 7), " ",
         align($u.objects, 5), " | ", align($v.physical, 8), " ", align($v.snap, 7), " ",
         align($v.objects, 5)
  # A constant ceiling: what holds for the first 150 steps (incl. both pins) holds at 500.
  var early: tuple[physical, snap: int64, objects: int]
  for u in bounded.usage[0 .. 4]:
    early = (max(early.physical, u.physical), max(early.snap, u.snap), max(early.objects, u.objects))
  for u in bounded.usage[5 .. ^1]:
    doAssert u.physical <= early.physical + early.physical div 4, "disk grows: " & $u
    doAssert u.snap <= early.snap + early.snap div 4, "index.snap grows: " & $u
    doAssert u.objects <= early.objects + 32, "index grows: " & $u
  doAssert bounded.usage[^1].physical * 2 < unbounded.usage[^1].physical

proc testReplayAndRefs(base: string) =
  ## Cold byte-0 replay, ref namespaces, shallow re-post, changing the horizon, SHA-1.
  let dir = base / "replay"
  var ds = openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 4096)
  let sub = ds.post(gokCommit, commitBody(ds.tree([]), @[], "sub"))
  var steps: seq[Step]
  proc advance(ds: RoCaosDiskStore, name: string) =
    let i = steps.len
    steps.add(ds.makeStep(i, (if i == 0: @[] else: @[steps[^1].commit]), sub))
    doAssert ds.pinGitRef256(name, steps[^1].commit)
  for i in 0 ..< 12:
    ds.advance("refs/heads/main")
    if i == 5: doAssert ds.pinGitRef256("refs/notes/full", steps[^1].commit)
  ds.setCommitHorizon(2)
  for _ in 0 ..< 3: ds.gcCycle()
  # `refs/notes/*` keeps its whole history; between it and the head window is a gap.
  for k in [0, 5, 9, 10, 11]: ds.checkStep(steps[k])
  for k in [6, 7, 8]: doAssert not ds.live(steps[k].commit)
  # A boundary commit, parent gone, can be posted again; a new one on a pruned parent cannot.
  let body = ds.content(steps[9].commit)
  doAssert ds.postGitObject256(gokCommit, body).ok
  doAssert not ds.postGitObject256(gokCommit,
    commitBody(steps[11].root, @[steps[7].commit], "orphan")).ok
  ds.close()

  doAssert not fileExists(dir / "index.snap")
  ds = openRoCaosDiskStore(dir, graceEpochs = 1)
  doAssert not ds.lastRecovery.usedIndexSnapshot
  doAssert ds.store.commitHorizonDepth == 2
  for k in [0, 5, 9, 10, 11]: ds.checkStep(steps[k])
  for k in [6, 7, 8]: doAssert not ds.live(steps[k].commit)

  # Raising the horizon revives what is still recoverable; unlimited stays openable.
  for i in 12 ..< 16: ds.advance("refs/heads/main")
  ds.advanceEpoch()
  discard ds.sweepGcStage1Tombstone()
  doAssert not ds.live(steps[12].commit)
  ds.setCommitHorizon(3)
  doAssert ds.live(steps[12].commit)
  ds.setCommitHorizon(0)
  for _ in 0 ..< 3: ds.gcCycle()
  for k in 9 ..< 16: ds.checkStep(steps[k])
  ds.writeIndexSnapshot()
  let snap = readFile(dir / "index.snap")
  doAssert ord(snap[7]) == 7, "a once-shallow store is RIS1 v7"
  ds.close()
  ds = openRoCaosDiskStore(dir)
  doAssert ds.store.commitHorizonDepth == 0 and ds.store.historyShallow
  ds.verifyFullDiskContents()
  ds.close()

  # Without a horizon the snapshot stays `v6`.
  var plain = openRoCaosDiskStore(base / "plain")
  discard plain.blob("x")
  plain.writeIndexSnapshot()
  plain.close()
  doAssert ord(readFile(base / "plain" / "index.snap")[7]) == 6

  # SHA-1 refs live under an internal prefix and follow the same classes.
  var s1 = openRoCaosDiskStore(base / "sha1", graceEpochs = 1)
  s1.setCommitHorizon(1)
  let t = s1.postGitObject160(gokTree, newSeq[byte]())
  doAssert t.ok
  var chain: seq[Digest160]
  for i in 0 ..< 4:
    var c = "tree " & t.hex40 & "\n"
    if i > 0: c.add("parent " & digest160ToHex(chain[^1]) & "\n")
    c.add("author A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\n" & $i & "\n")
    let r = s1.postGitObject160(gokCommit, bytes(c))
    doAssert r.ok, r.err
    chain.add(r.oid160)
    doAssert s1.pinGitRef160("refs/heads/main", r.oid160)
  for _ in 0 ..< 3: s1.gcCycle()
  for i, oid in chain:
    doAssert s1.getGitObject160(oid).ok == (i >= 2), "sha1 step " & $i
  s1.close()

let base = getTempDir() / ("rocaos_horizon_" & $getCurrentProcessId())
removeDir(base)
createDir(base)
try:
  testReplayAndRefs(base)
  testLoop(base)
finally:
  removeDir(base)
echo "  -> test_rocaos_horizon_gc PASS"

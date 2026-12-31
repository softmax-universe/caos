## Historical tree-free rotary checkpoints, exact dual-hash Git bytes, GC and crash recovery.
import std/[algorithm, os, osproc, posix, tables]
import ../src/[rocaos_crypto, rocaos_cell, rocaos_store, rocaos_disk]
{.push warning[UnusedImport]: off.}
import ./test_rocaos_rolling_wal # Wave 2.1 suite, runs on import
{.pop.}

proc bytes(s: string): seq[byte] =
  for ch in s: result.add(byte(ord(ch)))
proc text(b: openArray[byte]): string =
  for x in b: result.add(char(x))
proc copyStore(src, dst: string) =
  removeDir(dst)
  createDir(dst)
  for kind, p in walkDir(src):
    if kind == pcFile: copyFile(p, dst / extractFilename(p))
proc diskImage(dir: string): seq[tuple[name, body: string]] =
  for kind, p in walkDir(dir):
    if kind == pcFile: result.add((extractFilename(p), readFile(p)))
  result.sort()
proc get(d: RoCaosDiskStore, oid: Digest256, touch = false): seq[byte] =
  let got = if isSha1Key(oid): d.getGitObject160(narrowOid160(oid), true, touch)
            else: d.getGitObject256(oid, true, touch)
  doAssert got.ok, oidHex(oid)
  doAssert gitObjectKey(gitKindString(got.kind), got.content, isSha1Key(oid)).digest == oid
  got.serializedGitObject
proc pin(d: RoCaosDiskStore, name: string, oid: Digest256): bool =
  if isSha1Key(oid): d.pinGitRef160(name, narrowOid160(oid), checkExpectedOld = true)
  else: d.pinGitRef256(name, oid, checkExpectedOld = true)
proc post(d: RoCaosDiskStore, kind: GitObjectKind, body: seq[byte], sha1: bool): Digest256 =
  if sha1:
    let r = d.postGitObject160(kind, body)
    doAssert r.ok, r.err
    widenOid160(r.oid160)
  else:
    let r = d.postGitObject256(kind, body)
    doAssert r.ok, r.err
    r.oid256
proc checkGit(d: RoCaosDiskStore, roots: seq[Digest256], dir: string, sha1: bool) =
  removeDir(dir)
  let format = if sha1: "sha1" else: "sha256"
  var shorts: seq[Digest160]
  for r in roots: shorts.add(narrowOid160(r))
  let pack = if sha1: d.store.exportGitObjectsClosureAsPackV2Sha1(shorts)
             else: d.store.exportGitObjectsClosureAsPackV2(roots)
  let (o, rc) = execCmdEx("/usr/bin/git init --bare --object-format=" & format & " " & quoteShell(dir))
  doAssert rc == 0, o
  let path = dir / "objects" / "pack" / "history.pack"
  writeFile(path, text(pack))
  let (idx, irc) = execCmdEx("/usr/bin/git --git-dir=" & quoteShell(dir) & " index-pack --strict " & quoteShell(path))
  doAssert irc == 0, idx
  let (fs, frc) = execCmdEx("/usr/bin/git --git-dir=" & quoteShell(dir) & " fsck --full")
  doAssert frc == 0, fs
  for oid in roots:
    let bodyPath = dir / "body"
    let (_, rrc) = execCmdEx("/usr/bin/git --git-dir=" & quoteShell(dir) & " cat-file tree " & oidHex(oid) &
                              " > " & quoteShell(bodyPath))
    doAssert rrc == 0
    let expected = d.get(oid)
    let parsed = parseRawGitObjectHeader(expected)
    doAssert readFile(bodyPath) == text(expected[parsed.bodyOffset .. ^1])

proc runHistory(base: string, sha1: bool) =
  let dir = base / (if sha1: "h1" else: "h256")
  var d = openRoCaosDiskStore(dir, maxSegmentBytes = 1024)
  discard d.registerHandle("h", mrArgTreeCurry, 9)
  discard d.registerHandle("overlay", mrArgTreeCurry, 9)
  let ip = default(OverlayIPv6)
  let coords: ArgTreeCoords5 = [1'u8, 2, 3, 4, 5]
  var historical = initTable[Digest256, seq[byte]]()
  var roots: seq[Digest256]
  var expectedLeaves = initTable[string, seq[byte]]()
  let empty = d.publishTreeCheckpoint([], sha1)
  doAssert empty.ok
  let commit = d.post(gokCommit, bytes("tree " & oidHex(empty.root) &
    "\nauthor Test <t@example.invalid> 1 +0000\ncommitter Test <t@example.invalid> 1 +0000\n\nGitlink target\n"), sha1)
  # Gitlinks are explicit checkpoint metadata, not disguised blob-bearing rotary cells.
  let extra = [GitTreeLeaf(path: "vendor", mode: "160000", oid: commit)]
  proc write(path, value: string) =
    let b = bytes(value)
    doAssert d.putBulkOrGitDelta("h", path, b, coords, ip).ok
    expectedLeaves[path] = b
  proc checkpoint() =
    let before = d.packObjectLocs.len
    let r = d.checkpointHandleTree("h", sha1, extra)
    doAssert r.ok, r.err
    roots.add(r.root)
    # Independent oracle: hash raw leaf bytes, then walk a separate path trie. SHA-256 also
    # compares with the existing boundary materializer (without the explicit gitlink).
    var leaves = @extra
    for path, body in expectedLeaves:
      leaves.add(GitTreeLeaf(path: path, mode: "100644", oid: gitObjectKey("blob", body, sha1).digest))
    let plan = planTreeRecipes(leaves, sha1)
    doAssert plan.ok and plan.root == r.root
    for recipe in plan.recipes:
      let raw = gitObjectKey("tree", serializeTreeRecipe(recipe.entries, sha1), sha1).rawObj
      historical[recipe.oid] = raw
      doAssert d.get(recipe.oid) == raw
      doAssert recipe.oid notin d.packObjectLocs, "checkpoint wrote an interior slab record"
      doAssert d.store.gitObjects256[recipe.oid].isTreeRecipe
    if not sha1: doAssert d.packObjectLocs.len == before
    for oid, raw in historical: doAssert d.get(oid) == raw
    # Repeating an unchanged step adds a tiny empty-delta publication, no duplicate recipes.
    let count = d.store.gitObjects256.len
    doAssert d.checkpointHandleTree("h", sha1, extra).root == r.root
    doAssert d.store.gitObjects256.len == count

  write("src/deep/a", "first")
  write("src/same", "unchanged")
  checkpoint()
  write("src/deep/a", "second")
  checkpoint()
  # Nested curry/move preserves canonical c and leaves; remove old paths explicitly.
  doAssert d.putBulkOrGitDelta("overlay", "nested/b", bytes("overlay"), coords, ip).ok
  discard d.curryArgTreeHandles("h", "h", "overlay", "moved", 2, 7)
  expectedLeaves["moved/nested/b"] = bytes("overlay")
  doAssert d.deleteHandleEntry("h", "src/deep/a")
  expectedLeaves.del("src/deep/a")
  checkpoint()
  write("moved/nested/b", "replacement")
  doAssert d.deleteHandleEntry("h", "src/same")
  expectedLeaves.del("src/same")
  checkpoint()
  doAssert d.store.stats.interiorGitTreesCreated == 0

  # Retain only an earlier tree through a commit/ref. CAS failure must mutate nothing.
  let oldCommit = d.post(gokCommit, bytes("tree " & oidHex(roots[0]) &
    "\nauthor Test <t@example.invalid> 2 +0000\ncommitter Test <t@example.invalid> 2 +0000\n\nHistorical\n"), sha1)
  doAssert d.pin("refs/history", oldCommit)
  d.syncOrdered()
  let old = diskImage(dir)
  doAssert not d.pin("refs/history", roots[^1])
  doAssert diskImage(dir) == old
  # Invalid publication is a zero-mutation error, including malformed paths and namespace.
  for bad in [GitTreeLeaf(path: "a//b", mode: "100644", oid: commit),
              GitTreeLeaf(path: ".git/config", mode: "100644", oid: commit),
              GitTreeLeaf(path: "bad", mode: "100644", oid: commit)]:
    let count = d.store.gitObjects256.len
    doAssert not d.publishTreeCheckpoint([bad], sha1).ok
    doAssert count == d.store.gitObjects256.len and diskImage(dir) == old

  proc checkAll() =
    for oid, raw in historical: doAssert d.get(oid) == raw
    d.verifyFullDiskContents()
  checkAll()
  for snapshot in [true, false]:
    d.close(writeSnapshot = snapshot)
    if not snapshot: removeFile(dir / IndexSnapshotFileName)
    d = openRoCaosDiskStore(dir)
    doAssert not d.lastRecovery.hadTruncation
    doAssert d.lastRecovery.usedIndexSnapshot == snapshot
    checkAll()
  checkGit(d, roots, base / "git", sha1)

  # P3 touch keeps a tombstoned historical tree's P2 closure beyond the original grace window.
  discard d.sweepGcStage1Tombstone()
  d.advanceEpoch(false)
  discard d.get(roots[1], true)
  d.advanceEpoch(false)
  discard d.sweepGcStage2Reclaim()
  doAssert d.store.gitObjects256[roots[1]].lifecycle == olcTombstoned
  # P5/P8 pin revives old recipes and every blob/subtree/gitlink descendant.
  doAssert d.pin("refs/revived", roots[1])
  doAssert d.store.gitObjects256[roots[1]].lifecycle == olcLive
  d.advanceEpoch(false)
  discard d.sweepGcStage2Reclaim()
  doAssert d.get(roots[0]).len > 0 and d.get(roots[1]).len > 0
  doAssert d.get(commit).len > 0 # P1 gitlink target
  doAssert d.store.gitObjects256[roots[^1]].lifecycle == olcReclaimed
  discard d.rollPackSegment()
  discard d.compactSparseSegments(1.0)
  d.verifyFullDiskContents()
  for snap in [true, false]:
    d.close(writeSnapshot = snap)
    if not snap: removeFile(dir / IndexSnapshotFileName)
    d = openRoCaosDiskStore(dir)
    doAssert not d.lastRecovery.hadTruncation
    doAssert d.get(roots[0]).len > 0 and d.get(roots[1]).len > 0
    doAssert d.store.gitObjects256[roots[^1]].lifecycle == olcReclaimed
    d.verifyFullDiskContents()
  d.close()

proc runStepDeltas(base: string) =
  ## A step costs its changed entries, not the directory, and the persisted forms decode in
  ## any order: after reclaim + republish the delta-base hints of two recipes form a cycle.
  let dir = base / "delta"
  var d = openRoCaosDiskStore(dir)
  let a = d.post(gokBlob, bytes("a"), false)
  let b = d.post(gokBlob, bytes("b"), false)
  var leaves: seq[GitTreeLeaf]
  for i in 0 ..< 300:
    leaves.add(GitTreeLeaf(path: "wide/file_" & $i, mode: "100644", oid: a))
  let first = d.publishTreeCheckpoint(leaves)
  doAssert first.ok
  var before = d.walEndOffset
  leaves[7].oid = b
  let second = d.publishTreeCheckpoint(leaves)
  doAssert second.ok and d.walEndOffset - before < 700, $(d.walEndOffset - before)
  let images = [d.get(first.root), d.get(second.root)]
  doAssert d.pin("refs/second", second.root)
  discard d.sweepGcStage1Tombstone()
  d.advanceEpoch(false)
  d.advanceEpoch(false)
  discard d.sweepGcStage2Reclaim()
  doAssert d.store.gitObjects256[first.root].lifecycle == olcReclaimed
  # `second` was built on `first`, which is gone; now rebuild `first` on top of `second`.
  leaves[7].oid = a
  doAssert d.publishTreeCheckpoint(leaves).root == first.root
  for snapshot in [true, false]:
    d.close(writeSnapshot = snapshot)
    if snapshot: doAssert getFileSize(dir / IndexSnapshotFileName) < 40_000
    else: removeFile(dir / IndexSnapshotFileName)
    d = openRoCaosDiskStore(dir)
    doAssert d.lastRecovery.usedIndexSnapshot == snapshot and not d.lastRecovery.hadTruncation
    doAssert d.get(first.root) == images[0] and d.get(second.root) == images[1]
    d.verifyFullDiskContents()
  d.close()

proc runFaults(base: string) =
  let dir = base / "fault"
  var d = openRoCaosDiskStore(dir)
  let blob = d.postGitObject256(gokBlob, bytes("leaf"))
  let start = d.walEndOffset
  let r = d.publishTreeCheckpoint([GitTreeLeaf(path: "a/b", mode: "100644", oid: blob.oid256)])
  doAssert r.ok
  d.close()
  let wal = readFile(dir / walSegmentFileName(1))
  let last = wal[int(start)..^1]
  let copy = base / "cut"
  # Every byte cut of the new operation: no partial publication may appear, no leaf lost.
  for cut in 0 ..< last.len:
    copyStore(dir, copy)
    writeFile(copy / walSegmentFileName(1), wal[0 ..< int(start)] & last[0 ..< cut])
    let opened = openRoCaosDiskStore(copy)
    doAssert opened.probeGitObject256(r.root) == gosMissing
    doAssert opened.headGitObject256(blob.oid256, countTouch = false)
    doAssert opened.walEndOffset == start
    opened.close()
  # Corrupt a recipe byte followed by a valid frame: startup must refuse without repairs.
  d = openRoCaosDiskStore(dir)
  d.advanceEpoch(false)
  d.close()
  for snapshot in [false, true]:
    copyStore(dir, copy)
    if snapshot:
      let x = openRoCaosDiskStore(copy)
      x.writeIndexSnapshot()
      x.close()
      # Invalidate snapshot to demand byte-0 verification.
      writeFile(copy / IndexSnapshotFileName, "RIS1 invalid")
    var bad = readFile(copy / walSegmentFileName(1))
    bad[int(start)+100] = char(ord(bad[int(start)+100]) xor 1)
    writeFile(copy / walSegmentFileName(1), bad)
    let before = diskImage(copy)
    var refused = false
    try:
      let x = openRoCaosDiskStore(copy)
      x.close()
    except RoCaosCorruptionError: refused = true
    doAssert refused and diskImage(copy) == before
  # Authenticated but inconsistent recipe (hash/entries mismatch), even as the final frame.
  copyStore(dir, copy)
  var bad = bytes(wal)
  bad[int(start)+100] = bad[int(start)+100] xor 1
  let tag = sha256Digest(bad.toOpenArray(int(start), bad.len-17))
  for i in 0..<16: bad[bad.len-16+i] = tag[i]
  writeFile(copy / walSegmentFileName(1), text(bad))
  let before = diskImage(copy)
  var refused = false
  try:
    let x = openRoCaosDiskStore(copy)
    x.close()
  except RoCaosCorruptionError: refused = true
  doAssert refused and diskImage(copy) == before

proc main() =
  let base = "/tmp/rocaos_history_" & $getCurrentProcessId()
  removeDir(base)
  createDir(base)
  defer: removeDir(base)
  for sha1 in [false, true]: runHistory(base, sha1)
  runStepDeltas(base)
  runFaults(base)
  echo "HISTORICAL TREE RECIPES: dual-hash rotary steps, interiors, GC, reopen, Git fsck and faults PASS."

when isMainModule: main()

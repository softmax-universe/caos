## Wave 2.1: writer lock, rolling WAL segments, post-snapshot reclamation, `cells.slab` compaction.
## Runs on import (`test_rocaos_history.nim` imports it) and on its own.

import std/[algorithm, base64, os, posix, strutils, tables]
import ../src/[rocaos_crypto, rocaos_cell, rocaos_store, rocaos_disk, rocaos_reader,
              rocaos_deflate]
import ./test_rocaos_legacy_fixtures

const SmallWal = 4096'i64

proc toBytes(s: string): seq[byte] =
  for c in s: result.add(byte(ord(c)))

proc tmpDir(name: string): string =
  result = getTempDir() / ("rocaos_wal_" & name & "_" & $getCurrentProcessId())
  removeDir(result)

proc dirImage(dir: string): seq[(string, string)] =
  for kind, path in walkDir(dir):
    if kind == pcFile: result.add((extractFilename(path), readFile(path)))
  result.sort()

proc walFiles(dir: string): seq[string] =
  for (name, _) in dirImage(dir):
    if name.endsWith(".wal"): result.add(name)

proc openSmall(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, maxWalSegmentBytes = SmallWal)

proc postBlobs(ds: RoCaosDiskStore, tag: string, n: int): seq[Digest256] =
  for i in 0 ..< n:
    let r = ds.postGitObject256(gokBlob, toBytes(tag & " blob " & $i))
    doAssert r.ok
    result.add(r.oid256)

proc checkBlobs(ds: RoCaosDiskStore, tag: string, oids: seq[Digest256]) =
  for i, oid in oids:
    let got = ds.getGitObject256(oid)
    doAssert got.ok and got.content == toBytes(tag & " blob " & $i), "lost blob " & $i

proc refusesUnchanged(dir: string, what: string) =
  let before = dirImage(dir)
  var refused = false
  try:
    openSmall(dir).close()
  except RoCaosCorruptionError:
    refused = true
  doAssert refused, what & ": expected RoCaosCorruptionError"
  doAssert dirImage(dir) == before, what & ": refusal mutated the store"

proc flip(path: string, at: int) =
  var data = readFile(path)
  data[at] = char(ord(data[at]) xor 0x40)
  writeFile(path, data)

proc lockedOut(dir: string): bool =
  try:
    openSmall(dir).close()
  except RoCaosLockedError:
    result = true

proc waitOk(pid: Pid) =
  var status: cint
  doAssert waitpid(pid, status, 0) == pid
  doAssert WIFEXITED(status) and WEXITSTATUS(status) == 0, "child failed"

proc testWriterLock() =
  let dir = tmpDir("lock")
  defer: removeDir(dir)
  var ds = openSmall(dir)
  let oids = ds.postBlobs("lock", 3)
  let before = dirImage(dir)
  doAssert lockedOut(dir), "a second handle in one process must be refused"
  var pid = fork()
  doAssert pid >= 0
  if pid == 0:
    exitnow(if lockedOut(dir): 0 else: 1)
  waitOk(pid)
  doAssert dirImage(dir) == before
  ds.close()

  # A child holds the lock until it exits, without ever calling `close`.
  var up, down: array[2, cint]
  doAssert pipe(up) == 0 and pipe(down) == 0
  pid = fork()
  doAssert pid >= 0
  var byte1 = 'x'
  if pid == 0:
    discard close(down[1])
    let held = openSmall(dir)
    discard write(up[1], addr byte1, 1)
    discard read(down[0], addr byte1, 1)
    exitnow(if held.isOpen: 0 else: 1)
  doAssert read(up[0], addr byte1, 1) == 1
  let whileHeld = dirImage(dir)
  doAssert lockedOut(dir)
  doAssert dirImage(dir) == whileHeld
  doAssert write(down[1], addr byte1, 1) == 1
  waitOk(pid)
  for fd in [up[0], up[1], down[0], down[1]]: discard close(fd)
  ds = openSmall(dir)
  ds.checkBlobs("lock", oids)
  ds.close()

proc testRollingAndRecovery() =
  let dir = tmpDir("roll")
  let copy = tmpDir("roll_copy")
  defer: removeDir(dir); removeDir(copy)
  var ds = openSmall(dir)
  let early = ds.postBlobs("early", 2)
  ds.writeIndexSnapshot() # covers segment 1: nothing to prune
  let oids = ds.postBlobs("roll", 600)
  ds.close()
  let segments = walFiles(dir)
  doAssert segments.len >= 11, "expected >= 10 rollovers, got " & $segments
  for name in segments:
    doAssert getFileSize(dir / name) < SmallWal + 1024
  proc clone() =
    removeDir(copy)
    copyDir(dir, copy)

  # Nothing pruned: a damaged snapshot falls back to byte-0 replay across every segment.
  clone()
  flip(copy / IndexSnapshotFileName, 40)
  var re = openSmall(copy)
  doAssert re.lastRecovery.snapshotFallbackUsed
  re.checkBlobs("early", early)
  re.checkBlobs("roll", oids)
  re.close()

  # Power cut in the active segment: only its torn last frame goes.
  clone()
  removeFile(copy / IndexSnapshotFileName)
  let active = segments[^1]
  writeFile(copy / active, readFile(copy / active)[0 ..< ^7])
  re = openSmall(copy)
  doAssert re.lastRecovery.hadTruncation
  re.checkBlobs("roll", oids[0 ..< ^1])
  doAssert not re.headGitObject256(oids[^1])
  re.close()

  # Power cut while a new segment's header was being written.
  clone()
  let next = walSegmentFileName(uint32(segments.len + 1))
  writeFile(copy / next, "RWL1\0\0")
  re = openSmall(copy)
  re.checkBlobs("roll", oids)
  doAssert not fileExists(copy / next)
  discard re.postBlobs("after", 100)
  re.close()
  openSmall(copy).close()

  # Damage inside the history is refused without touching anything.
  for snap in [true, false]:
    template damaged(what: string, body: untyped) =
      clone()
      if not snap: removeFile(copy / IndexSnapshotFileName)
      body
      refusesUnchanged(copy, what & (if snap: " (snapshot)" else: " (cold)"))
    let victim = segments[3]
    let size = int(getFileSize(dir / victim))
    damaged("mid-segment bit flip"): flip(copy / victim, size div 2)
    damaged("flip in the last frame of a sealed segment"): flip(copy / victim, size - 20)
    damaged("missing segment"): removeFile(copy / victim)
    damaged("lost tail of a sealed segment"):
      writeFile(copy / victim, readFile(copy / victim)[0 ..< size div 2])

  # Checkpoint: everything older than the covered segment goes, and the snapshot is now required.
  clone()
  re = openSmall(copy)
  re.writeIndexSnapshot()
  re.close()
  doAssert walFiles(copy) == @[active]
  re = openSmall(copy)
  doAssert re.lastRecovery.usedIndexSnapshot
  re.checkBlobs("early", early)
  re.checkBlobs("roll", oids)
  re.close()

  # Power cut between the snapshot rename and the unlinks: the next open finishes them.
  for name in segments[0 ..< ^1]:
    if name != segments[1]: copyFile(dir / name, copy / name)
  re = openSmall(copy)
  doAssert walFiles(copy) == @[active]
  re.checkBlobs("roll", oids)
  re.close()

  flip(copy / IndexSnapshotFileName, 40)
  refusesUnchanged(copy, "damaged index.snap after pruning")
  removeFile(copy / IndexSnapshotFileName)
  refusesUnchanged(copy, "missing index.snap after pruning")

proc testLegacyUpgrade() =
  let dir = tmpDir("legacy")
  defer: removeDir(dir)
  var ds = openRoCaosDiskStore(dir)
  let old = ds.postBlobs("old", 40)
  ds.close()
  # The single-file layout: the same frames under the old name, and no lock file.
  moveFile(dir / walSegmentFileName(1), dir / HandlesWalFileName)
  removeFile(dir / WriterLockFileName)
  let legacy = readFile(dir / HandlesWalFileName)

  ds = openSmall(dir)
  ds.checkBlobs("old", old)
  let fresh = ds.postBlobs("new", 80)
  ds.close()
  doAssert readFile(dir / HandlesWalFileName) == legacy, "the legacy WAL is never appended to"
  doAssert fileExists(dir / walSegmentFileName(2))
  ds = openSmall(dir)
  ds.checkBlobs("old", old)
  ds.checkBlobs("new", fresh)
  ds.writeIndexSnapshot()
  ds.close()
  doAssert not fileExists(dir / HandlesWalFileName) and walFiles(dir).len == 1
  ds = openSmall(dir)
  ds.checkBlobs("old", old)
  ds.checkBlobs("new", fresh)
  ds.close()

  # A snapshot of a legacy store with no new writes still supersedes `handles.wal`.
  removeDir(dir)
  ds = openRoCaosDiskStore(dir)
  let only = ds.postBlobs("only", 5)
  ds.close()
  moveFile(dir / walSegmentFileName(1), dir / HandlesWalFileName)
  openSmall(dir).close(writeSnapshot = true)
  doAssert walFiles(dir) == @[walSegmentFileName(1)]
  ds = openSmall(dir)
  ds.checkBlobs("only", only)
  ds.close()
  flip(dir / IndexSnapshotFileName, 40)
  refusesUnchanged(dir, "damaged index.snap after pruning handles.wal")

proc allocated(path: string): int64 =
  var info: Stat
  doAssert stat(path.cstring, info) == 0
  int64(info.st_blocks) * 512

proc unpack(dir: string, files: seq[LegacyFile]) =
  removeDir(dir)
  createDir(dir)
  for f in files:
    var packed: seq[byte]
    for c in decode(f.data): packed.add(byte(ord(c)))
    var plain: seq[byte]
    doAssert zlibDecompress(packed, 1 shl 20, plain)
    var text = ""
    for b in plain: text.add(char(b))
    writeFile(dir / f.name, text)

proc testLegacySnapshots() =
  ## `RIS1` v1 and v5 with `handles.wal`, written by the previous engine, post-snapshot tail included.
  let dir = tmpDir("fixtures")
  defer: removeDir(dir)
  proc has(ds: RoCaosDiskStore, hex, body: string) =
    let got = ds.getGitObject256(hex)
    doAssert got.ok and got.content == toBytes(body), "lost " & body
  for (files, before, beforeBody, after, afterBody) in [
      (LegacyV1, V1Before, "legacy v1 before snapshot", V1After, "legacy v1 after snapshot"),
      (LegacyV5, V5Leaf, "legacy v5 workspace leaf", V5After, "legacy v5 after snapshot")]:
    unpack(dir, files)
    for round in 0 .. 2:
      var ds = openSmall(dir)
      if round < 2: doAssert ds.lastRecovery.usedIndexSnapshot
      ds.has(before, beforeBody)
      ds.has(after, afterBody)
      if "ws" in ds.store.workspaces:
        let entry = ds.store.handles["h"].entries["a/inline"]
        let got = ds.getGitObject256(entry.gitBlobOid)
        doAssert got.ok and got.content == toBytes("cell payload")
      ds.verifyFullDiskContents()
      ds.close(writeSnapshot = round == 1)
    doAssert not fileExists(dir / HandlesWalFileName)

proc testBoundedChurn() =
  let dir = tmpDir("churn")
  defer: removeDir(dir)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 8192, maxWalSegmentBytes = SmallWal,
                               syncEveryCommit = false)
  discard ds.registerHandle("agent", mrArgTreeCurry, ownerAcl = 7'u32)
  let ip = deriveOverlayIpv6(toBytes("churn"))
  var live: Table[string, seq[byte]]
  proc put(i: int, path: string, slot: int) =
    let body = toBytes("step " & $i)
    doAssert ds.putBulkOrGitDelta("agent", path, body, [1'u8, 1, 1, 1, uint8(slot)], ip,
                                  hlcTick = uint64(i + 1)).ok
    live[path] = body
  put(0, "keep/first", 80)
  let keptOid = gitBlobDigestOnly(toBytes("step 0"))
  var reader: RoCaosSnapshotReader
  var peak = 0'i64
  for i in 1 .. 4000:
    put(i, "f/" & $(i mod 8), i mod 8)
    if i mod 25 == 0:
      ds.syncOrdered()
      ds.advanceEpoch()
      discard ds.sweepGcStage1Tombstone()
      ds.advanceEpoch()
      ds.advanceEpoch()
      discard ds.sweepGcStage2Reclaim()
      discard ds.compactSparseSegments(0.9)
    if i == 100:
      reader = ds.openSnapshotReader()
    if i mod 200 == 0:
      ds.writeIndexSnapshot()
      doAssert walFiles(dir).len == 1
    if i mod 200 == 199:
      ds.syncOrdered()
      var used = allocated(dir / CellsSlabFileName)
      for (name, _) in dirImage(dir):
        if name.endsWith(".wal") or name.startsWith("pack_delta."):
          used += allocated(dir / name)
      peak = max(peak, used)
  let apparent = getFileSize(dir / CellsSlabFileName)
  doAssert apparent >= 4000 * CellBytes
  doAssert allocated(dir / CellsSlabFileName) < apparent div 2, "dead cells were not reclaimed"
  doAssert peak < 1024 * 1024, "WAL + cells + pack disk grew to " & $peak

  # The reader opened before many rewrites still reads through its old descriptor.
  var kind: GitObjectKind
  var raw: seq[byte]
  doAssert reader.readObject(keptOid, kind, raw).ok
  reader.close()

  ds.close(writeSnapshot = true)
  ds = openRoCaosDiskStore(dir)
  ds.verifyFullDiskContents()
  for path, body in live:
    let entry = ds.store.handles["agent"].entries[path]
    let got = ds.getGitObject256(entry.gitBlobOid)
    doAssert got.ok and got.content == body, "lost live entry " & path
  put(5000, "f/1", 1) # writes still land after compaction
  ds.close()
  ds = openRoCaosDiskStore(dir)
  ds.verifyFullDiskContents()
  ds.close()

testWriterLock()
testRollingAndRecovery()
testLegacyUpgrade()
testLegacySnapshots()
testBoundedChurn()
echo "ROCAOS writer lock, rolling WAL and bounded reclamation tests passed."

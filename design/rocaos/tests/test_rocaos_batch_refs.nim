## Release gates of atomic multi-ref write batches, reader ref snapshots, lazy `.ridx`
## descriptors and the reader doctor (`docs/BATCH_COMMIT_AND_PACK_INGEST.md`,
## `docs/READER_DOCTOR.md`).

import std/[algorithm, locks, os, posix, strutils, tables]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

let root = "/tmp/rocaos_batch_refs_" & $getCurrentProcessId()

const
  Main = "refs/heads/main"
  Side = "refs/heads/side"
  Gone = "refs/heads/gone"

proc bytes(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  if s.len > 0: copyMem(addr result[0], unsafeAddr s[0], s.len)

proc noise(seed, len: int): seq[byte] =
  var x = uint64(seed) * 0x9E3779B97F4A7C15'u64 or 1
  for i in 0 ..< len:
    x = x xor (x shl 13); x = x xor (x shr 7); x = x xor (x shl 17)
    result.add(byte(x and 255))

type Gen = tuple[blob, tree, commit: Digest256, bodies: array[3, seq[byte]]]

proc gen(seed: int, sha1 = false): Gen =
  ## A blob, its tree and a commit of it.
  proc key(kind: string, body: seq[byte]): Digest256 = gitObjectKey(kind, body, sha1).digest
  let blob = noise(seed + (if sha1: 100_000 else: 0), 700)
  result.blob = key("blob", blob)
  var tree = bytes("100644 f\0")
  for i in 0 ..< (if sha1: 20 else: 32): tree.add(result.blob[i])
  result.tree = key("tree", tree)
  let c = bytes("tree " & oidHex(result.tree) &
                "\nauthor a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n")
  result.commit = key("commit", c)
  result.bodies = [blob, tree, c]

proc stage(ds: RoCaosDiskStore, g: Gen) =
  let sha1 = isSha1Key(g.blob)
  for i, kind in [gokBlob, gokTree, gokCommit]:
    if sha1: doAssert ds.postGitObject160(kind, g.bodies[i]).ok
    else: doAssert ds.postGitObject256(kind, g.bodies[i]).ok

proc present(ds: RoCaosDiskStore, g: Gen): int =
  for oid in [g.blob, g.tree, g.commit]:
    if oid in ds.store.gitObjects256: inc result

proc present(r: RoCaosSnapshotReader, g: Gen): int =
  for i, oid in [g.blob, g.tree, g.commit]:
    var kind: GitObjectKind
    var raw: seq[byte]
    let got = r.readObject(oid, kind, raw)
    if got.live:
      doAssert got.ok and raw.len > g.bodies[i].len and raw[^g.bodies[i].len .. ^1] == g.bodies[i]
      inc result

proc dirImage(dir: string): Table[string, string] =
  for kind, path in walkDir(dir):
    let name = extractFilename(path)
    if kind == pcFile and name != "rocaos.lock": result[name] = readFile(path)

proc ok(res: tuple[status: WriteBatchStatus, err: string]) =
  doAssert res.status == wbsOk, res.err

proc at(g: Gen): Digest160 = narrowOid160(g.commit)

# ---------------------------------------------------------------------------
# (a) one stale expected ref rejects the whole batch
# ---------------------------------------------------------------------------

proc staleRefRejectsAll() =
  let dir = root / "stale"
  var ds = openRoCaosDiskStore(dir)
  let first = gen(1)
  let first1 = gen(1, sha1 = true)
  doAssert ds.beginWriteBatch()
  ds.stage(first)
  ds.stage(first1)
  ok ds.batchCasRef256(Main, first.commit, checkExpectedOld = true)
  ok ds.batchCasRef256(Gone, first.commit)
  ok ds.batchCasRef160(Main, first1.at, checkExpectedOld = true)
  ok ds.commitWriteBatch()
  let refs = ds.gitRefSnapshot()
  let image = dirImage(dir)

  let next = gen(2)
  let next1 = gen(2, sha1 = true)
  proc refused(stale: proc(ds: RoCaosDiskStore), want: WriteBatchStatus) =
    doAssert ds.beginWriteBatch()
    ds.stage(next)
    ds.stage(next1)
    ok ds.batchCasRef256(Main, next.commit, first.commit, true) # would be fine on its own
    ok ds.batchCasRef256(Side, next.commit, checkExpectedOld = true)
    ok ds.batchDeleteRef256(Gone, first.commit, true)
    stale(ds)
    let res = ds.commitWriteBatch()
    doAssert res.status == want, $res
    doAssert not ds.inWriteBatch
    doAssert ds.present(next) == 0 and ds.present(next1) == 0
    doAssert ds.gitRefSnapshot() == refs and dirImage(dir) == image

  refused(proc(ds: RoCaosDiskStore) = ok(ds.batchCasRef160(Main, next1.at, next1.at, true)),
          wbsRefConflict)
  refused(proc(ds: RoCaosDiskStore) =
            ok(ds.batchCasRef160(Main, next1.at, checkExpectedOld = true)), wbsRefConflict)
  refused(proc(ds: RoCaosDiskStore) = ok(ds.batchDeleteRef160(Side)), wbsRefNotFound)
  refused(proc(ds: RoCaosDiskStore) = ok(ds.batchCasRef160(Side, gen(9, true).at)), wbsClosure)

  # Naming a ref twice, or a ref of the other namespace's object, rolls the batch back at once.
  doAssert ds.batchCasRef256(Main, first.commit).status == wbsNoBatch
  doAssert ds.beginWriteBatch()
  ds.stage(next)
  ok ds.batchCasRef256(Main, next.commit)
  doAssert ds.batchDeleteRef256(Main).status == wbsInvalid
  doAssert ds.commitWriteBatch().status == wbsInvalid
  doAssert ds.present(next) == 0 and dirImage(dir) == image

  # The same updates with current values all apply; a target may be staged after its ref.
  doAssert ds.beginWriteBatch()
  ok ds.batchCasRef256(Main, next.commit, first.commit, true)
  ok ds.batchCasRef256(Side, next.commit, checkExpectedOld = true)
  ok ds.batchDeleteRef256(Gone, first.commit, true)
  ds.stage(next)
  ok ds.commitWriteBatch()
  # A batch of refs alone is one frame too, and survives replay.
  doAssert ds.beginWriteBatch()
  ok ds.batchCasRef160("refs/tags/v1", first1.at)
  ok ds.batchDeleteRef256(Side)
  let syncs = ds.fsyncCountWal
  ok ds.commitWriteBatch()
  doAssert ds.fsyncCountWal == syncs + 1
  let final = ds.gitRefSnapshot()
  ds.close()
  ds = openRoCaosDiskStore(dir)
  doAssert ds.gitRefSnapshot() == final and final.len == 3 and ds.present(next) == 3
  ds.verifyFullDiskContents()
  ds.close()

# ---------------------------------------------------------------------------
# (b) readers see old or new objects and refs, never a mix
# ---------------------------------------------------------------------------

const Generations = 40

var
  storeLock: Lock
  shared: RoCaosDiskStore
  committed: int    ## Under `storeLock`
  writerDone: bool  ## Under `storeLock`
  gens: seq[Gen]

proc check(r: RoCaosSnapshotReader, g: int) =
  ## `r` was opened when generation `g` was the last one committed.
  let main = r.getRef256(Main)
  let side = r.getRef256(Side)
  doAssert main.ok and main.oid256 == gens[g].commit
  doAssert side.ok and side.oid256 == gens[g].commit
  let listed = r.listRefs()
  doAssert listed.len == 2 and listed[0].name == Main and listed[0].target == gens[g].commit and
           listed[1].name == Side and listed[1].target == gens[g].commit
  doAssert r.present(gens[g]) == 3
  if g + 1 < gens.len: doAssert r.present(gens[g + 1]) == 0

proc readLoop(opened: ptr int) {.thread.} =
  {.cast(gcsafe).}:
    var held: seq[tuple[r: RoCaosSnapshotReader, g: int]]
    var done = false
    while not done:
      var r: RoCaosSnapshotReader
      var g: int
      withLock storeLock:
        r = openSnapshotReader(shared)
        g = committed
        done = writerDone
      check(r, g)
      inc opened[]
      if held.len < 3 and opened[] mod 5 == 0: held.add((r, g))
      else: r.close()
      for h in held: check(h.r, h.g) # old views stay old
    for h in held: h.r.close()

proc snapshotIsolation() =
  let dir = root / "isolation"
  shared = openRoCaosDiskStore(dir, maxSegmentBytes = 2048, syncEveryCommit = false)
  for i in 0 .. Generations: gens.add(gen(200 + i))
  doAssert shared.beginWriteBatch()
  shared.stage(gens[0])
  ok shared.batchCasRef256(Main, gens[0].commit)
  ok shared.batchCasRef256(Side, gens[0].commit)
  ok shared.commitWriteBatch()

  # A reader opened in the middle of a batch sees none of it, also after the commit.
  doAssert shared.beginWriteBatch()
  shared.stage(gens[1])
  ok shared.batchCasRef256(Main, gens[1].commit)
  ok shared.batchCasRef256(Side, gens[1].commit)
  let during = openSnapshotReader(shared)
  ok shared.commitWriteBatch()
  committed = 1
  check(during, 0)
  during.close()

  initLock(storeLock)
  var readers: array[2, Thread[ptr int]]
  var opened: array[2, int]
  for i in 0 .. 1: createThread(readers[i], readLoop, addr opened[i])
  for g in 2 .. Generations:
    withLock storeLock:
      doAssert shared.beginWriteBatch()
      shared.stage(gens[g])
      ok shared.batchCasRef256(Main, gens[g].commit, gens[g - 1].commit, true)
    sleep(1) # readers open while the batch is staged
    withLock storeLock:
      ok shared.batchCasRef256(Side, gens[g].commit, gens[g - 1].commit, true)
      ok shared.commitWriteBatch()
      committed = g
      if g mod 10 == 0:
        discard shared.sweepGcStage1Tombstone()
        discard shared.compactSparseSegments(0.9)
    sleep(1)
  withLock storeLock: writerDone = true
  joinThreads(readers)
  deinitLock(storeLock)
  doAssert opened[0] > 0 and opened[1] > 0
  shared.close()

# ---------------------------------------------------------------------------
# (c) a power cut anywhere in a commit leaves all of it or nothing
# ---------------------------------------------------------------------------

type State = tuple[objects: int, refs: seq[(string, string)]]

proc stateOf(ds: RoCaosDiskStore, batch: openArray[Gen]): State =
  for g in batch: result.objects += ds.present(g)
  for k, v in ds.gitRefSnapshot(): result.refs.add((k, oidHex(v)))
  result.refs.sort()

var cuts = 0

proc recovers(image: Table[string, string], batch: seq[Gen], want: State, base: Gen,
              what: string, maxSeg: int64) =
  let dir = root / "cut"
  removeDir(dir)
  createDir(dir)
  for name, content in image: writeFile(dir / name, content)
  inc cuts
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = maxSeg)
  let got = ds.stateOf(batch)
  doAssert got == want, what & ": " & $got
  doAssert ds.present(base) == 3, what
  ds.verifyFullDiskContents()
  if cuts mod 16 == 0: # the recovered store takes a new batch and keeps it
    doAssert ds.beginWriteBatch()
    ds.stage(gen(999))
    ok ds.batchCasRef256("refs/heads/after", gen(999).commit)
    ok ds.commitWriteBatch()
    ds.close()
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = maxSeg)
    doAssert ds.present(gen(999)) == 3 and ds.getGitRef256("refs/heads/after").ok, what
  ds.close()

iterator prefixes(before, after: int): int =
  ## Every length near both ends, and a sample in between.
  for n in before ..< after:
    if n - before < 24 or after - n < 24 or (n - before) mod 127 == 0: yield n

proc numbered(image: Table[string, string], prefix: string): seq[string] =
  for name in image.keys:
    if name.startsWith(prefix): result.add(name)
  result.sort()

proc powerCut(maxSeg, maxWal: int64, snapshotBefore: bool) =
  let dir = root / ("power_" & $maxSeg & "_" & $maxWal & "_" & $snapshotBefore)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = maxSeg)
  ds.maxWalSegmentBytes = maxWal
  let base = gen(300)
  doAssert ds.beginWriteBatch()
  ds.stage(base)
  ok ds.batchCasRef256(Main, base.commit)
  ok ds.batchCasRef256(Gone, base.commit)
  ok ds.commitWriteBatch()
  if snapshotBefore: ds.writeIndexSnapshot()
  ds.syncOrdered()
  let a = dirImage(dir)
  let batch = @[gen(301), gen(302), gen(303, sha1 = true)]
  let old = ds.stateOf(batch)
  doAssert ds.beginWriteBatch()
  for g in batch: ds.stage(g)
  ok ds.batchCasRef256(Main, batch[1].commit, base.commit, true)
  ok ds.batchCasRef256(Side, batch[0].commit, checkExpectedOld = true)
  ok ds.batchDeleteRef256(Gone, base.commit, true)
  ok ds.batchCasRef160(Main, batch[2].at, checkExpectedOld = true)
  ok ds.commitWriteBatch()
  let new = ds.stateOf(batch)
  doAssert old != new and new.objects == 9 and old.objects == 0
  let b = dirImage(dir)
  ds.writeIndexSnapshot()
  let c = dirImage(dir)
  ds.close()

  # 1. Slab data, segment by segment (rollover creates files), with the WAL as before. A WAL
  #    segment rolled ahead of the commit may be there partly.
  var image = a
  for name in b.numbered("handles."):
    if name notin a:
      for n in prefixes(0, b[name].len):
        var cut = image
        cut[name] = b[name][0 ..< n]
        recovers(cut, batch, old, base, "rolled wal " & name & " " & $n, maxSeg)
  for name in b.numbered("pack_delta."):
    let have = a.getOrDefault(name).len
    doAssert b[name][0 ..< have] == a.getOrDefault(name)
    for n in prefixes(have, b[name].len):
      var cut = image
      cut[name] = b[name][0 ..< n]
      recovers(cut, batch, old, base, "slab " & name & " " & $n, maxSeg)
    image[name] = b[name]

  # 2. Every length of the WAL append: old until the last byte of the batch frame.
  recovers(image, batch, old, base, "slabs durable, no frame", maxSeg)
  var grown = 0
  for name in b.numbered("handles."):
    if not name.endsWith(".wal") or b[name] == a.getOrDefault(name): continue
    inc grown
    let have = a.getOrDefault(name).len
    for n in have ..< b[name].len:
      var cut = image
      cut[name] = b[name][0 ..< n]
      recovers(cut, batch, old, base, "wal " & name & " " & $n, maxSeg)
    image[name] = b[name]
  doAssert grown >= 1
  recovers(image, batch, new, base, "frame durable", maxSeg)

  # 3. The `.ridx` of each segment the batch sealed: absent, partly written, renamed.
  for name in b.numbered("pack_delta_"):
    if name in a: continue
    for n in prefixes(0, b[name].len):
      var cut = image
      cut[name & ".tmp"] = b[name][0 ..< n]
      recovers(cut, batch, new, base, "ridx tmp " & name & " " & $n, maxSeg)
    image[name] = b[name]
    recovers(image, batch, new, base, "ridx " & name, maxSeg)

  # 4. The index snapshot after it: temporary file, rename, then the unlink of what it replaces.
  let snap = c["index.snap"]
  for n in prefixes(0, snap.len):
    var cut = b
    cut["index.snap.tmp"] = snap[0 ..< n]
    recovers(cut, batch, new, base, "snapshot tmp " & $n, maxSeg)
  var renamed = b
  for name, content in c: renamed[name] = content
  recovers(renamed, batch, new, base, "snapshot renamed, old files left", maxSeg)
  recovers(c, batch, new, base, "snapshot done", maxSeg)

# ---------------------------------------------------------------------------
# Lazy `.ridx` descriptors and the reader doctor
# ---------------------------------------------------------------------------

proc openFds(): int =
  for _ in walkDir("/proc/self/fd"): inc result

proc descriptorsAndDoctor() =
  let dir = root / "doctor"
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 1024)
  var all: seq[Gen]
  for i in 0 ..< 12:
    all.add(gen(400 + i))
    doAssert ds.beginWriteBatch()
    ds.stage(all[i])
    ok ds.batchCasRef256(Main, all[i].commit)
    ok ds.commitWriteBatch()
  var slabs, ridx = 0
  for kind, path in walkDir(dir):
    let name = extractFilename(path)
    if name.startsWith("pack_delta."): inc slabs
    if name.endsWith(".ridx"): inc ridx
  doAssert ridx == slabs - 1 and ridx > 4

  let before = openFds()
  let r = openSnapshotReader(ds)
  doAssert openFds() - before == ridx + 2, "sealed slabs, the active one and cells.slab"

  let image = dirImage(dir)
  let d = r.doctor()
  doAssert d.healthy, $d.errors & $d.scrub.findings
  doAssert d.scrubbed and d.scrub.ridxChecked == ridx and d.segments.len == slabs
  doAssert d.liveObjects == 36 and d.tombstonedObjects == 0 and d.wouldTombstone == 33, $(d.liveObjects, d.tombstonedObjects, d.wouldTombstone, d.reclaimedObjects)
  doAssert d.walSegments >= 1 and d.walBytes > 0 and d.walTailFrames > 0
  doAssert dirImage(dir) == image and openFds() - before == ridx + 2
  var touched = 0
  for _ in r.touchedOids: inc touched
  doAssert touched == 0, "the doctor is not traffic"
  doAssert not r.doctor(fullScrub = false).scrubbed

  # The writer goes on, collects and compacts; the old reader still reports its own moment.
  doAssert ds.sweepGcStage1Tombstone() == d.wouldTombstone
  let collected = openSnapshotReader(ds)
  let after = collected.doctor()
  doAssert after.healthy, $after.errors & $after.scrub.findings
  doAssert after.tombstonedObjects == 33 and after.tombstonedUnreachable == 33 and
           after.wouldTombstone == 0 and after.liveObjects == 3
  collected.close()
  ds.advanceEpoch()
  ds.advanceEpoch()
  ds.advanceEpoch()
  doAssert ds.sweepGcStage2Reclaim() > 0
  doAssert ds.compactSparseSegments(0.9).segmentsCompacted > 0
  let late = r.scrub()
  doAssert late.ok and late.ridxChecked == ridx, "unlinked indexes are still checked"
  let old = r.doctor()
  doAssert old.healthy and old.liveObjects == 36, $old.errors & $old.scrub.findings
  r.close()
  let now = openSnapshotReader(ds)
  doAssert now.doctor().healthy

  # Damage to an index on disk is found although no descriptor was pinned for it.
  var damaged = false
  for kind, path in walkDir(dir):
    if not damaged and path.endsWith(".ridx"):
      let f = open(path, fmReadWriteExisting)
      f.setFilePos(getFileSize(path) - 1)
      let last = readFile(path)[^1]
      f.write(char(uint8(last) xor 1'u8))
      f.close()
      damaged = true
  doAssert damaged and not now.doctor().healthy
  now.close()
  ds.close()

proc doctorAgreesWithGc(horizon: int) =
  ## The dry run predicts GC stage 1 over a delta-compressed history with handle-less roots.
  var ds = openRoCaosDiskStore(root / ("dry" & $horizon), maxSegmentBytes = 4096)
  if horizon > 0: ds.setCommitHorizon(horizon)
  var text = noise(7, 3000)
  var parent = ""
  var head: Digest256
  for step in 0 ..< 12:
    text[step * 100] = byte(step)
    let blob = ds.postGitObject256(gokBlob, text)
    var tree = bytes("100644 f\0")
    for b in blob.oid256: tree.add(b)
    let t = ds.postGitObject256(gokTree, tree)
    let c = ds.postGitObject256(gokCommit, bytes("tree " & t.hex64 & "\n" & parent &
                                "author a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n"))
    doAssert blob.ok and t.ok and c.ok, c.err
    parent = "parent " & c.hex64 & "\n"
    head = c.oid256
  doAssert ds.pinGitRef256(Main, head)
  doAssert ds.postGitObject256(gokBlob, noise(8, 100)).ok # unreachable
  let r = openSnapshotReader(ds)
  let d = r.doctor()
  r.close()
  doAssert d.healthy, $d.errors & $d.scrub.findings
  doAssert d.commitHorizon == horizon
  let swept = ds.sweepGcStage1Tombstone()
  doAssert d.wouldTombstone == swept and swept > 0, $(horizon, d.wouldTombstone, swept)
  ds.close()

removeDir(root)
createDir(root)
try:
  staleRefRejectsAll()
  snapshotIsolation()
  powerCut(DefaultMaxSegmentBytes, DefaultMaxWalSegmentBytes, false)
  powerCut(1024, DefaultMaxWalSegmentBytes, false) # slab rollover inside the batch
  powerCut(1024, MinMaxWalSegmentBytes, true)      # and a WAL segment roll after a snapshot
  descriptorsAndDoctor()
  doctorAgreesWithGc(0)
  doctorAgreesWithGc(3)
  echo "  -> test_rocaos_batch_refs PASS (", cuts, " power-cut images)"
finally:
  removeDir(root)

## Sealed-segment `.ridx` indexes at 100k+ objects: `O(segments)` reader open, random `GET`,
## reader threads across GC and compaction, damaged and missing index files.
## Build with `--threads:on --mm:atomicArc -d:useMalloc`.

import std/[algorithm, monotimes, os, random, strutils, tables, times]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader, rocaos_scrub]

const
  Objects = 100_000
  SegmentBytes = 1024 * 1024

proc micros(since: MonoTime): float =
  float(inNanoseconds(getMonoTime() - since)) / 1000.0

proc pct(samples: var seq[float], p: float): float =
  samples.sort()
  samples[min(samples.high, int(p * float(samples.len)))]

proc bytes(s: string): seq[byte] =
  for c in s: result.add(byte(c))

proc body(i: int): seq[byte] = bytes("ridx object " & $i & "\n")

proc post(ds: RoCaosDiskStore, kind: GitObjectKind, content: seq[byte]): Digest256 =
  let res = ds.postGitObject256(kind, content)
  doAssert res.ok, res.err
  res.oid256

proc expectBody(r: RoCaosSnapshotReader, oid: Digest256, content: seq[byte],
                tag = "blob") =
  var kind: GitObjectKind
  var raw: seq[byte]
  let got = r.readObject(oid, kind, raw)
  doAssert got.live and got.ok, "reader cannot read " & oidHex(oid)
  doAssert raw == bytes(tag & " " & $content.len & "\0") & content

type Job = tuple[r: RoCaosSnapshotReader, oids: ptr seq[Digest256], stop, failures: ptr int]

proc readLoop(job: Job) {.thread.} =
  {.cast(gcsafe).}:
    var rng = initRand(7)
    var rounds = 0
    while atomicLoadN(job.stop, ATOMIC_RELAXED) == 0 or rounds < 2000:
      let i = rng.rand(job.oids[].high)
      var kind: GitObjectKind
      var raw: seq[byte]
      let got = job.r.readObject(job.oids[][i], kind, raw)
      if not (got.live and got.ok): atomicInc(job.failures[])
      inc rounds

proc ridxFiles(dir: string): seq[string] =
  for path in walkFiles(dir / "*.ridx"): result.add(path)
  result.sort()

proc openStore(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = SegmentBytes,
                      syncEveryCommit = false)

proc run() =
  let started = getMonoTime()
  let dir = "/tmp/rocaos_ridx_scale_" & $getCurrentProcessId()
  removeDir(dir)
  defer: removeDir(dir)
  var ds = openStore(dir)

  # Objects of every storage form, sealed by what follows.
  doAssert ds.registerHandle("h", mrArgTreeCurry, 7'u32) != nil
  var rng = initRand(5)
  var big = newSeq[byte](3000) # bulk handle blob: slab record
  for b in big.mitems: b = byte(rng.rand(255))
  var edited = big
  edited[1500] = edited[1500] xor 1
  let small = bytes("cell backed handle blob")
  for (path, content, leaf) in [("big", big, 1'u8), ("small", small, 2'u8),
                                ("edited", big, 3'u8), ("edited", edited, 3'u8)]:
    doAssert ds.putBulkOrGitDelta("h", path, content, [70'u8, 1, 1, 1, leaf],
                                  default(OverlayIPv6), hlcTick = 1).ok
  let checkpoint = ds.checkpointHandleTree("h", false)
  doAssert checkpoint.ok, checkpoint.err

  var oids = newSeq[Digest256](Objects)
  for i in 0 ..< Objects:
    oids[i] = ds.post(gokBlob, body(i))
    if i mod 500 == 499: ds.syncOrdered() # bounds the pending bytes each append copies

  # One commit keeps every 50th object alive through GC.
  var entries: seq[tuple[name: string, oid: Digest256]]
  var kept: seq[int]
  for i in countup(0, Objects - 1, 50):
    entries.add(("f" & align($i, 7, '0'), oids[i]))
    kept.add(i)
  var tree: seq[byte]
  for e in entries:
    tree.add(bytes("100644 " & e.name & "\0"))
    tree.add(e.oid)
  let root = ds.post(gokTree, tree)
  let commit = bytes("tree " & oidHex(root) & "\nauthor a <a> 0 +0000\n" &
                     "committer a <a> 0 +0000\n\nkeep\n")
  let head = ds.post(gokCommit, commit)
  doAssert ds.pinGitRef256("refs/heads/main", head)
  discard ds.rollPackSegment()
  ds.writeIndexSnapshot()

  let segments = ds.activeSegmentIds().len
  var stats = ds.ridxStats()
  doAssert segments >= 8 and stats.mapped == segments - 1, $(segments, stats)
  doAssert ridxFiles(dir).len == segments - 1
  doAssert stats.overlay < 16, "overlay holds sealed objects: " & $stats

  var t: MonoTime
  # The writer keeps only what is not sealed (and handle-referenced blobs) in memory.
  proc expectCold(ds: RoCaosDiskStore) =
    let n = ds.hotIndexEntries()
    doAssert n.hot < 64 and n.cold >= Objects, "writer hot tables: " & $n
    doAssert ds.store.gitObjects256.hot.len < 64 and ds.store.packBlobs.hot.len < 64
  ds.expectCold()
  doAssert getFileSize(dir / "index.snap") < 512 * 1024, "index.snap still lists sealed keys"

  # The file-only scrubber (no open) reads the header of a cold `index.snap`.
  let scrubbed = scrubDir(dir)
  doAssert scrubbed.findings.len == 0, $scrubbed.findings

  # Writer HEAD / GET / P2 on cold objects leave them cold where nothing changes.
  doAssert ds.headGitObject256(oids[1])
  doAssert oids[1] in ds.store.gitObjects256 and oids[1] in ds.packObjectLocs
  doAssert ds.store.gitObjects256[head].commitTreeOid == root
  doAssert ds.store.gitObjects256[root].treeEntries.len == kept.len
  for i in countup(1, Objects - 1, 9973):
    let got = ds.getGitObject256(oids[i])
    doAssert got.ok and got.content == body(i)
  doAssert ds.post(gokTree, tree) == root
  ds.writeIndexSnapshot()
  ds.expectCold()

  # Snapshot open.
  ds.close()
  var coldOpen: seq[float]
  for _ in 0 ..< 5:
    t = getMonoTime()
    ds = openStore(dir)
    coldOpen.add(micros(t) / 1000.0)
    doAssert ds.lastRecovery.usedIndexSnapshot
    ds.expectCold()
    ds.close()
  let openMs = pct(coldOpen, 0.0)
  doAssert openMs < 35.0, "snapshot open " & $openMs & " ms"
  ds = openStore(dir)

  # Reader open.
  var opens: seq[float]
  for _ in 0 ..< 200:
    let t = getMonoTime()
    let r = openSnapshotReader(ds)
    opens.add(micros(t))
    r.close()
  let openP50 = pct(opens, 0.5)
  doAssert openP50 < 500.0, "reader open p50 " & $openP50 & " us"

  # Random GET.
  var reader = openSnapshotReader(ds)
  var gets: seq[float]
  for _ in 0 ..< 5000:
    let i = rng.rand(Objects - 1)
    t = getMonoTime()
    var kind: GitObjectKind
    var raw: seq[byte]
    let got = reader.readObject(oids[i], kind, raw)
    gets.add(micros(t))
    doAssert got.live and got.ok
    doAssert raw == bytes("blob " & $body(i).len & "\0") & body(i)
  reader.expectBody(gitObjectKey("blob", big, false).digest, big)
  reader.expectBody(gitObjectKey("blob", edited, false).digest, edited)
  reader.expectBody(gitObjectKey("blob", small, false).digest, small)
  reader.expectBody(head, commit, "commit")
  reader.expectBody(root, tree, "tree")
  var kind: GitObjectKind
  var raw: seq[byte]
  doAssert reader.readObject(checkpoint.root, kind, raw).ok and kind == gokTree
  doAssert reader.headObject(sha256Digest(bytes("absent"))) == gosMissing
  var touched = 0
  for oid in reader.touchedOids: inc touched
  doAssert touched > 1000

  # Reader threads keep their view while GC reclaims and compaction unlinks what they read.
  var sample: seq[Digest256]
  for i in countup(1, Objects - 1, 97): sample.add(oids[i])
  var stop, failures: int
  var threads: array[2, Thread[Job]]
  for th in threads.mitems:
    createThread(th, readLoop, (reader, addr sample, addr stop, addr failures))
  discard ds.sweepGcStage1Tombstone()
  let between = openSnapshotReader(ds) # state bits renewed: tombstones are visible
  doAssert between.headObject(oids[1]) == gosTombstonedRecoverable
  doAssert between.headObject(oids[0]) == gosLive
  doAssert reader.headObject(oids[1]) == gosLive
  discard ds.post(gokBlob, body(1)) # revival
  let revived = openSnapshotReader(ds)
  doAssert revived.headObject(oids[1]) == gosLive
  doAssert between.headObject(oids[1]) == gosTombstonedRecoverable
  between.close()
  revived.close()
  for _ in 0 ..< 2: ds.advanceEpoch()
  let reclaimed = ds.sweepGcStage2Reclaim()
  let compacted = ds.compactSparseSegments(0.9)
  atomicStoreN(addr stop, 1, ATOMIC_RELAXED)
  joinThreads(threads)
  doAssert failures == 0, $failures & " reader failures"
  doAssert reclaimed > Objects div 2 and compacted.segmentsCompacted > 0
  for i in 0 ..< 100: reader.expectBody(oids[i], body(i))
  reader.close()

  proc verify(ds: RoCaosDiskStore) =
    let r = openSnapshotReader(ds)
    for i in kept: r.expectBody(oids[i], body(i))
    r.expectBody(head, commit, "commit")
    r.expectBody(root, tree, "tree")
    doAssert r.headObject(oids[2]) == gosMissing
    r.close()

  ds.verify()
  discard ds.rollPackSegment() # compaction emptied the sealed set
  ds.writeIndexSnapshot()
  stats = ds.ridxStats()
  doAssert stats.mapped > 0 and ridxFiles(dir).len == stats.mapped and
    stats.mapped == ds.activeSegmentIds().len - 1
  ds.verifyFullDiskContents()
  ds.close()

  t = getMonoTime()
  ds = openStore(dir)
  let reopenMs = micros(t) / 1000.0
  doAssert ds.lastRecovery.usedIndexSnapshot
  stats = ds.ridxStats()
  doAssert stats.written == 0 and stats.rejected == 0, "sound files must be reused: " & $stats
  ds.verify()
  ds.close()

  # A crash after compaction unlinked a segment the last `index.snap` had cold keys in.
  block:
    let other = dir & "_unlink"
    removeDir(other)
    var cs = openStore(other)
    var live: seq[Digest256]
    for i in 0 ..< 20_000: live.add(cs.post(gokBlob, body(i)))
    discard cs.rollPackSegment()
    cs.writeIndexSnapshot()
    doAssert cs.hotIndexEntries().hot == 0
    doAssert cs.compactSparseSegments(1.0).segmentsCompacted > 0
    cs.syncOrdered()
    let crashed = dir & "_crashed"
    removeDir(crashed)
    copyDir(other, crashed) # the files as a power cut would leave them
    cs.close()
    for d in [crashed, other]:
      var again = openStore(d)
      for oid in live: doAssert again.headGitObject256(oid)
      again.verifyFullDiskContents()
      again.close()
      removeDir(d)

  # One flipped bit anywhere, or a truncation: the file is refused and rebuilt.
  let victim = ridxFiles(dir)[0]
  let segId = uint32(parseInt(victim.extractFilename[RidxPrefix.len ..< RidxPrefix.len + 6]))
  let good = readFile(victim)
  let count = (good.len - 16 - 1024 - 32) div 84
  doAssert count > 0
  var damaged: seq[string]
  for at in [0, 5, 9, 15, 16, 16 + 255 * 4 + 3, 1040, 1040 + count * 32,
             1040 + count * 32 + 17, good.len - 1]:
    var bad = good
    bad[at] = char(ord(bad[at]) xor 0x10)
    damaged.add(bad)
  damaged.add(good[0 ..< good.len - 7])
  damaged.add("")
  for bad in damaged:
    writeFile(victim, bad)
    doAssert openRidx(victim, segId) == nil, "damaged .ridx accepted"
  writeFile(victim, damaged[7])
  ds = openStore(dir)
  stats = ds.ridxStats()
  doAssert stats.rejected == 1 and stats.written == 1, $stats
  doAssert readFile(victim) == good
  ds.verify()
  ds.close()

  # A store without `.ridx` files (written by an earlier build) gets them; strays are removed.
  for path in ridxFiles(dir): removeFile(path)
  writeFile(ridxPath(dir, 999999), "stray")
  ds = openStore(dir)
  stats = ds.ridxStats()
  doAssert stats.written == stats.mapped and stats.mapped == ridxFiles(dir).len, $stats
  ds.verify()

  # Damaged slab bytes behind a sound index are reported, never returned or hidden.
  let meta = ds.packObjectLocs[oids[0]]
  doAssert meta.segId < ds.activeSegId
  let slab = packSegmentPath(dir, meta.segId)
  reader = openSnapshotReader(ds)
  let f = open(slab, fmReadWriteExisting)
  f.setFilePos(int64(meta.offset) + PackHeaderBytes)
  var one: array[1, byte]
  doAssert f.readBytes(one, 0, 1) == 1
  one[0] = one[0] xor 1
  f.setFilePos(int64(meta.offset) + PackHeaderBytes)
  doAssert f.writeBytes(one, 0, 1) == 1
  f.close()
  let got = reader.readObject(oids[0], kind, raw)
  doAssert got.live and not got.ok
  reader.close()
  ds.close()

  echo "  -> ridx scale PASS: objects=", Objects, " segments=", segments,
    " snapshot_open=", formatFloat(openMs, ffDecimal, 1), "ms",
    " reader_open p50=", formatFloat(openP50, ffDecimal, 1), "us p99=",
    formatFloat(pct(opens, 0.99), ffDecimal, 1), "us get p50=",
    formatFloat(pct(gets, 0.5), ffDecimal, 1), "us p99=",
    formatFloat(pct(gets, 0.99), ffDecimal, 1), "us snapshot reopen=",
    formatFloat(reopenMs, ffDecimal, 1), "ms reclaimed=", reclaimed, " compacted=",
    compacted.segmentsCompacted, " total=",
    formatFloat(micros(started) / 1e6, ffDecimal, 1), "s"

run()

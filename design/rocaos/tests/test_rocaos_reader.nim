## Differential test: a `RoCaosSnapshotReader` returns what the writer returned at open, across
## every storage form (cell-backed blobs, handle `REF_DELTA`s, `/object` zlib and deltas, tree
## recipes), and keeps doing so after later writes, two-stage GC, compaction and `close`.

import std/[os, random, tables]
import ../src/[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

type Expected = Table[Digest256, tuple[status: GitObjectStatus, raw: seq[byte]]]

proc capture(ds: RoCaosDiskStore): Expected =
  var oids: seq[Digest256]
  for oid, g in ds.store.gitObjects256:
    if g.lifecycle != olcReclaimed: oids.add(oid)
  for oid in oids:
    let live = ds.store.gitObjects256[oid].lifecycle == olcLive
    var raw: seq[byte]
    if live:
      let got = ds.store.getGitObject256InMemory(oid, countTouch = false)
      doAssert got.ok, "writer cannot read " & oidHex(oid)
      raw = got.serializedGitObject
    result[oid] = ((if live: gosLive else: gosTombstonedRecoverable), raw)

proc check(r: RoCaosSnapshotReader, expected: Expected) =
  for oid, want in expected:
    doAssert r.headObject(oid) == want.status
    var kind: GitObjectKind
    var raw: seq[byte]
    let res = r.readObject(oid, kind, raw)
    doAssert res.ok == (want.status == gosLive), "reader failed on " & oidHex(oid)
    doAssert raw == want.raw

proc run() =
  let dir = "/tmp/rocaos_reader_test_" & $getCurrentProcessId()
  removeDir(dir)
  defer: removeDir(dir)
  var rng = initRand(41)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 4096, syncEveryCommit = false)
  discard ds.registerHandle("h", mrArgTreeCurry, 7'u32)
  var bodies: seq[seq[byte]]
  var readers: seq[tuple[reader: RoCaosSnapshotReader, expected: Expected]]
  var cellBacked, handleDeltas, recipes, reclaimed, compacted = 0

  for step in 1 .. 240:
    var body: seq[byte]
    if bodies.len > 0 and step mod 3 == 0:
      body = bodies[rng.rand(bodies.high)]
      body[rng.rand(body.high)] = byte(rng.rand(255))
    else:
      let n = [rng.rand(1 .. 28), rng.rand(33 .. 800), rng.rand(900 .. 2500)][step mod 3]
      body = newSeq[byte](n)
      for b in body.mitems: b = byte(rng.rand(255))
    bodies.add(body)
    if step mod 4 == 0:
      doAssert ds.postGitObject256(gokBlob, body).ok
    else:
      let slot = step mod 7
      doAssert ds.putBulkOrGitDelta("h", "d/p" & $slot, body, [70'u8, 1, 1, 1, uint8(slot)],
        default(OverlayIPv6), hlcTick = uint64(step)).ok
    if step mod 25 == 0:
      let cp = ds.checkpointHandleTree("h", false)
      doAssert cp.ok, $step & ": " & cp.err
    if step mod 30 == 0:
      discard ds.sweepGcStage1Tombstone()
    if step mod 40 == 0:
      ds.advanceEpoch()
      reclaimed += ds.sweepGcStage2Reclaim()
      compacted += ds.compactSparseSegments(0.9).segmentsCompacted
    if step mod 20 == 0:
      for _, rec in ds.store.packBlobs:
        if rec.lifecycle != olcReclaimed:
          if rec.storedInCellSlabs: inc cellBacked
          if rec.kind == pskGitDelta: inc handleDeltas
      for _, g in ds.store.gitObjects256:
        if g.isTreeRecipe: inc recipes
      let reader = openSnapshotReader(ds)
      let expected = ds.capture()
      reader.check(expected)
      readers.add((reader, expected))

  ds.close()
  for item in readers:
    item.reader.check(item.expected)
    item.reader.close()
  doAssert cellBacked > 0 and handleDeltas > 0 and recipes > 0 and reclaimed > 0 and compacted > 0,
    $(cellBacked, handleDeltas, recipes, reclaimed, compacted)
  echo "  -> reader differential PASS: ", readers.len, " snapshots; cell-backed=", cellBacked,
    " handle-delta=", handleDeltas, " recipes=", recipes, " reclaimed=", reclaimed,
    " compacted=", compacted

run()

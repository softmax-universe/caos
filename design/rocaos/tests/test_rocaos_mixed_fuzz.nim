## Deterministic multi-seed state machine: handle writes, `/object` writes, deletes, refs,
## tree-free checkpoints (both namespaces), Stage-1/Stage-2 GC, `compactSparseSegments`, `index.snap`, and byte-0 cold reopen.

import std/[algorithm, os, random, strformat, strutils, tables]
import ../src/[rocaos_crypto, rocaos_cell, rocaos_store, rocaos_disk]

const
  Seeds = 0 ..< 8
  Steps = 260

proc makeBytes(rng: var Rand, n: int): seq[byte] =
  result = newSeq[byte](n)
  for i in 0 ..< n:
    result[i] = byte(rng.rand(0 .. 255))

proc fingerprint(ds: RoCaosDiskStore): string =
  ## Everything a caller can observe that a reopen has to preserve.
  var lines: seq[string]
  for oid, g in ds.store.gitObjects256:
    if g.lifecycle != olcReclaimed:
      lines.add("o " & oidHex(oid) & " " & $g.kind & " " & $g.lifecycle)
  for name, oid in ds.store.gitRefs256:
    lines.add("r " & name & " " & oidHex(oid))
  for hid, h in ds.store.handles:
    for path, e in h.entries:
      lines.add("h " & hid & " " & path & " " & (if e.hasGitBlob: oidHex(e.gitBlobOid) else: "-"))
  lines.sort()
  lines.join("\n")

proc audit(ds: RoCaosDiskStore, expected: Table[Digest256, seq[byte]]) =
  ds.verifyFullDiskContents()
  for oid, body in expected:
    if oid in ds.store.gitObjects256 and ds.store.gitObjects256[oid].lifecycle != olcReclaimed:
      let got = ds.store.getGitObject256InMemory(oid, allowTombstoned = true, countTouch = false)
      doAssert got.ok and got.content == body, "content mismatch for " & oidHex(oid)

proc runSeed(seed: int, trace: bool) =
  let dir = getEnv("ROCAOS_FUZZ_DIR", "/tmp") / "rocaos_mixed_fuzz_" & $getCurrentProcessId()
  removeDir(dir)
  defer: removeDir(dir)
  var rng = initRand(int64(seed) * 7919 + 17)
  const Cap = 2048'i64
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = Cap, syncEveryCommit = rng.rand(1) == 0)
  let handles = [("lww", mrLwwRegister), ("tree", mrArgTreeCurry), ("log", mrAppendLog),
                 ("cas", mrStrict3Way)]
  for (name, reducer) in handles:
    discard ds.registerHandle(name, reducer, 7'u32)
  var pool: seq[seq[byte]]
  var expected = initTable[Digest256, seq[byte]]()
  let ip = default(OverlayIPv6)

  proc pickPayload(rng: var Rand): seq[byte] =
    if pool.len > 0 and rng.rand(99) < 45:
      result = pool[rng.rand(pool.high)]
    elif pool.len > 0 and rng.rand(99) < 60:
      result = pool[rng.rand(pool.high)]
      if result.len > 0:
        for _ in 0 .. rng.rand(2):
          result[rng.rand(result.high)] = byte(rng.rand(255))
        if rng.rand(3) == 0: result.add(byte(rng.rand(255)))
    else:
      let n = case rng.rand(3)
        of 0: rng.rand(1 .. 28)
        of 1: rng.rand(33 .. 800)
        else: rng.rand(900 .. 1700)
      result = rng.makeBytes(n)
    pool.add(result)
    if pool.len > 24: pool.delete(0)

  var tick = 0'u64
  for step in 0 ..< Steps:
    var what = ""
    let choice = rng.rand(99)
    try:
      if choice < 28:
        let (hid, _) = handles[rng.rand(handles.high)]
        let slot = rng.rand(3)
        let body = rng.pickPayload()
        inc tick
        let h = ds.store.handles[hid]
        what = &"put {hid} p{slot} len={body.len}"
        let coords: ArgTreeCoords5 = [70'u8, 1, 1, 1, uint8(slot)]
        let ar = ds.putBulkOrGitDelta(hid, "d" & $(slot mod 2) & "/p" & $slot, body, coords, ip, hlcTick = tick,
          expectedParentC = h.headCommitC, hasExpectedParent = h.hasHeadCommit and rng.rand(9) > 0)
        if ar.ok: expected[gitBlobDigestOnly(body)] = body
      elif choice < 33:
        let (hid, _) = handles[rng.rand(handles.high)]
        var paths: seq[string]
        for p in ds.store.handles[hid].entries.keys: paths.add(p)
        paths.sort()
        if paths.len > 0:
          let p = paths[rng.rand(paths.high)]
          what = "delete " & hid & " " & p
          discard ds.deleteHandleEntry(hid, p)
      elif choice < 39:
        let sha1 = rng.rand(1) == 0
        what = "checkpoint sha1=" & $sha1
        let r = ds.checkpointHandleTree("tree", sha1)
        doAssert r.ok, r.err
        for oid, g in ds.store.gitObjects256:
          if g.isTreeRecipe and g.lifecycle != olcReclaimed:
            expected[oid] = serializeTreeRecipe(g.treeEntries, isSha1Key(oid))
        if rng.rand(2) == 0:
          let name = "refs/c" & $rng.rand(2)
          if sha1: doAssert ds.pinGitRef160(name, narrowOid160(r.root))
          else: doAssert ds.pinGitRef256(name, r.root)
      elif choice < 48:
        let body = rng.pickPayload()
        what = &"post blob len={body.len}"
        let r = ds.postGitObject256(gokBlob, body)
        doAssert r.ok, r.err
        expected[r.oid256] = body
      elif choice < 55:
        var blobs: seq[Digest256]
        for oid, g in ds.store.gitObjects256:
          if g.kind == gokBlob and g.lifecycle != olcReclaimed and not isSha1Key(oid): blobs.add(oid)
        blobs.sort(proc(a, b: Digest256): int = cmp(digestToHex(a), digestToHex(b)))
        var body: seq[byte]
        for k in 0 ..< min(blobs.len, rng.rand(1 .. 3)):
          for ch in "100644 f" & $k & "\0": body.add(byte(ord(ch)))
          body.add(@(blobs[rng.rand(blobs.high)]))
        what = "post tree"
        let r = ds.postGitObject256(gokTree, body)
        doAssert r.ok, r.err
        expected[r.oid256] = body
        if rng.rand(2) == 0:
          discard ds.pinGitRef256("refs/r" & $rng.rand(2), r.oid256)
      elif choice < 58:
        what = "unpin"
        discard ds.unpinGitRef256("refs/r" & $rng.rand(2))
      elif choice < 60:
        let (hid, _) = handles[rng.rand(handles.high)]
        what = "seal " & hid
        discard ds.sealHandle(hid)
      elif choice < 70:
        what = "epoch"
        ds.advanceEpoch(alignPageOnEpoch = rng.rand(1) == 0)
      elif choice < 76:
        what = "gc1"
        discard ds.sweepGcStage1Tombstone()
      elif choice < 82:
        what = "gc2"
        discard ds.sweepGcStage2Reclaim()
      elif choice < 88:
        what = "compact"
        discard ds.compactSparseSegments([0.3, 0.7, 1.0][rng.rand(2)])
      elif choice < 91:
        what = "snapshot"
        ds.writeIndexSnapshot()
      else:
        let mode = rng.rand(2)
        what = ["reopen", "reopen+snap", "reopen cold"][mode]
        ds.syncOrdered()
        let before = ds.fingerprint()
        ds.close(writeSnapshot = mode == 1)
        if mode == 2: removeFile(dir / IndexSnapshotFileName)
        ds = openRoCaosDiskStore(dir, maxSegmentBytes = Cap, syncEveryCommit = rng.rand(1) == 0)
        doAssert ds.lastRecovery.walBytesTruncated == 0 and ds.lastRecovery.walFramesRolledBack == 0,
          "committed frames rolled back: " & $ds.lastRecovery
        let after = ds.fingerprint()
        if before != after:
          let a = before.splitLines
          let b = after.splitLines
          var msg = "state changed across reopen:"
          for l in a:
            if l notin b: msg.add("\n - " & l)
          for l in b:
            if l notin a: msg.add("\n + " & l)
          doAssert false, msg
      if trace: echo step, " ", what
      ds.audit(expected)
    except CatchableError, Defect:
      echo "seed=", seed, " step=", step, " op=", what
      raise
  ds.close()

proc regressionRevivedBlobForgetsUnlinkedRecord() =
  ## An `/object` blob is reclaimed and its segment unlinked, then a handle writes the same
  ## bytes into `cells.slab`: the revived index entry must not name the old record.
  let dir = "/tmp/rocaos_mixed_revive_" & $getCurrentProcessId()
  removeDir(dir)
  defer: removeDir(dir)
  var ds = openRoCaosDiskStore(dir, maxSegmentBytes = 512)
  discard ds.registerHandle("h", mrLwwRegister, 1'u32)
  var rng = initRand(5)
  let body = rng.makeBytes(300)
  let oid = ds.postGitObject256(gokBlob, body).oid256
  doAssert ds.postGitObject256(gokBlob, rng.makeBytes(400)).ok # rolls the segment
  discard ds.sweepGcStage1Tombstone()
  ds.advanceEpoch()
  ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()
  doAssert ds.segments[1'u32].unlinked
  doAssert ds.putBulkOrGitDelta("h", "p", body, [70'u8, 1, 1, 1, 1], default(OverlayIPv6),
                                hlcTick = 1).ok
  ds.verifyFullDiskContents()
  for snapshot in [true, false]:
    ds.close(writeSnapshot = snapshot)
    if not snapshot: removeFile(dir / IndexSnapshotFileName)
    ds = openRoCaosDiskStore(dir, maxSegmentBytes = 512)
    doAssert ds.getGitObject256(oid).content == body
  ds.close()

proc regressionAliasedExpectedParent() =
  ## `expectedParentC = handle.headCommitC` must be logged as passed, not as overwritten.
  let dir = "/tmp/rocaos_mixed_alias_" & $getCurrentProcessId()
  removeDir(dir)
  defer: removeDir(dir)
  var ds = openRoCaosDiskStore(dir)
  discard ds.registerHandle("cas", mrStrict3Way, 1'u32)
  var h = ds.store.handles["cas"]
  for i, text in ["one", "two", "three"]:
    var body: seq[byte]
    for ch in text: body.add(byte(ord(ch)))
    doAssert ds.putBulkOrGitDelta("cas", "p", body, [70'u8, 1, 1, 1, 1], default(OverlayIPv6),
      hlcTick = uint64(i + 1), expectedParentC = h.headCommitC,
      hasExpectedParent = h.hasHeadCommit).ok
  let head = h.headCommitC
  ds.close()
  ds = openRoCaosDiskStore(dir)
  doAssert ds.store.handles["cas"].headCommitC == head
  doAssert ds.store.handles["cas"].conflictCells.len == 0
  ds.close()

when isMainModule:
  let only = getEnv("ROCAOS_FUZZ_SEED")
  if only.len > 0:
    runSeed(parseInt(only), getEnv("ROCAOS_FUZZ_TRACE").len > 0)
  else:
    regressionRevivedBlobForgetsUnlinkedRecord()
    regressionAliasedExpectedParent()
    var failed = 0
    var seeds: seq[int]
    for seed in Seeds: seeds.add(seed)
    if getEnv("ROCAOS_FUZZ_COUNT").len > 0:
      seeds = @[]
      let first = parseInt(getEnv("ROCAOS_FUZZ_FIRST", "0"))
      for seed in first ..< first + parseInt(getEnv("ROCAOS_FUZZ_COUNT")): seeds.add(seed)
    for seed in seeds:
      try:
        runSeed(seed, false)
      except CatchableError, Defect:
        echo getCurrentExceptionMsg()
        inc failed
    doAssert failed == 0, $failed & " mixed state-machine seeds failed"
    echo "ALL ", seeds.len, " MIXED HANDLE / OBJECT / GC / COMPACTION / REOPEN SEEDS PASSED."

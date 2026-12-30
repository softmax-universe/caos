## Replay actual Git repository objects (e.g. `softmax-universe/caos` commits, trees, and blobs)
## head-to-head through (a) loose `ext4` Git (`zlib`, `fsync` + `rename`) and (b) Arm B: Layer-1
## ring-free compressed/delta slabs (`postGitObject160`), including high-sample (`5,000`-read)
## warm-cache `p50 / p95 / p99` latencies on both HEAD-reachable and historical objects.

import std/[json, monotimes, os, osproc, sets, streams, strutils, tables]
import ./[rocaos_crypto, rocaos_store, rocaos_disk,
          bench_caos_trace, bench_caos_arms]

const
  RealGitSegmentBytes = 16'i64 * 1024 * 1024
  RealGitBranch = "refs/heads/main"
  DefaultCaosTip* = "91031d1175daaf35df568f9aef1d773ed1885315" ## 300 closed CAOS commits (3,609 objects)
  DefaultCaosdArchiveTree* = "d2fab2c1:.caos-data/server-repo.git" ## 5,197 real caosd server-repo.git objects

proc runGitCapture(repo, args: string): string =
  let cmd = "git -C " & quoteShell(repo) & " " & args
  let (output, rc) = execCmdEx(cmd)
  doAssert rc == 0, cmd & " failed: " & output
  output

proc loadAllBatchObjects(repo, scratchDir: string,
                         hexOids: seq[string]): Table[Digest160, TraceObj] =
  result = initTable[Digest160, TraceObj](hexOids.len * 2)
  if hexOids.len == 0:
    return
  let oidsPath = scratchDir / "batch_oids.txt"
  writeFile(oidsPath, hexOids.join("\n") & "\n")
  let cmd = "git -C " & quoteShell(repo) & " cat-file --batch < " & quoteShell(oidsPath)
  let p = startProcess("/bin/sh", args = ["-c", cmd], options = {})

  let outp = p.outputStream
  for _ in 0 ..< hexOids.len:
    let hdr = outp.readLine()
    let parts = hdr.split(' ')
    doAssert parts.len >= 3, "unexpected cat-file --batch header: " & hdr
    var oid: Digest160
    doAssert parseHexDigest160(parts[0], oid), "invalid SHA-1: " & parts[0]
    let kind =
      case parts[1]
      of "blob": gokBlob
      of "tree": gokTree
      of "commit": gokCommit
      else:
        quit("unsupported Git object type in real replay: " & parts[1], 4)
    let sz = parseInt(parts[2])
    var body = newSeq[byte](sz)
    if sz > 0:
      let got = outp.readData(addr body[0], sz)
      doAssert got == sz, "short read from git cat-file --batch"
    var nl: char
    discard outp.readData(addr nl, 1) # trailing LF after object payload
    doAssert oidOf(kind, body) == oid, "SHA-1 verification mismatch loading " & parts[0]
    result[oid] = TraceObj(kind: kind, oid: oid, body: body)

  let rc = p.waitForExit()
  p.close()
  doAssert rc == 0, "git cat-file --batch exited with " & $rc

proc emitTreeClosure(treeOid: Digest160, pool: Table[Digest160, TraceObj],
                     emitted: var HashSet[Digest160], stepObjs: var seq[TraceObj]) =
  if treeOid in emitted:
    return
  doAssert treeOid in pool, "missing tree in closed Git DAG: " & digest160ToHex(treeOid)
  let tObj = pool[treeOid]
  doAssert tObj.kind == gokTree
  var pos = 0
  while pos < tObj.body.len:
    let modeStart = pos
    while tObj.body[pos] != byte(ord(' ')): inc pos
    var modeStr = newString(pos - modeStart)
    for i in modeStart ..< pos: modeStr[i - modeStart] = char(tObj.body[i])
    inc pos # skip space
    while tObj.body[pos] != 0'u8: inc pos
    inc pos # skip NUL
    var child: Digest160
    for i in 0 ..< 20: child[i] = tObj.body[pos + i]
    pos += 20
    if modeStr == "160000":
      continue
    elif modeStr == "40000" or modeStr == "040000":
      emitTreeClosure(child, pool, emitted, stepObjs)
    else:
      if child notin emitted:
        doAssert child in pool, "missing blob in closed Git DAG: " & digest160ToHex(child)
        emitted.incl(child)
        stepObjs.add(pool[child])
  emitted.incl(treeOid)
  stepObjs.add(tObj)

proc parseCommitTreeAndParents(body: seq[byte]): tuple[tree: Digest160, parents: seq[Digest160]] =
  var s = newString(body.len)
  for i, b in body: s[i] = char(b)
  for line in s.split('\n'):
    if line.len == 0:
      break
    if line.startsWith("tree "):
      doAssert parseHexDigest160(line[5 .. ^1].strip(), result.tree)
    elif line.startsWith("parent "):
      var p: Digest160
      doAssert parseHexDigest160(line[7 .. ^1].strip(), p)
      result.parents.add(p)

proc loadRealGitTrace*(repoDir, scratchDir, tipSpec: string): tuple[trace: Trace, tipHex: string] =
  let tipHex = runGitCapture(repoDir, "rev-parse " & quoteShell(tipSpec)).strip()
  let commitLines = runGitCapture(
    repoDir, "rev-list --reverse --topo-order " & quoteShell(tipHex)
  ).strip().splitlines()
  doAssert commitLines.len > 0, "no commits found for " & tipHex

  let objLines = runGitCapture(
    repoDir, "rev-list --objects " & quoteShell(tipHex)
  ).strip().splitlines()
  var seenHex = initHashSet[string]()
  var allHex: seq[string]
  for line in objLines:
    if line.len == 0: continue
    let h = line.split(' ')[0]
    if h notin seenHex:
      seenHex.incl(h)
      allHex.add(h)

  let pool = loadAllBatchObjects(repoDir, scratchDir, allHex)
  var emitted = initHashSet[Digest160]()
  var lastCommit, lastTree: Digest160

  for cHex in commitLines:
    var cOid: Digest160
    doAssert parseHexDigest160(cHex.strip(), cOid)
    let cObj = pool[cOid]
    let parsed = parseCommitTreeAndParents(cObj.body)
    for p in parsed.parents:
      doAssert p in emitted, "topological order violation: parent " & digest160ToHex(p) &
                             " not emitted before " & cHex
    var stepObjs: seq[TraceObj]
    emitTreeClosure(parsed.tree, pool, emitted, stepObjs)
    if cOid notin emitted:
      emitted.incl(cOid)
      stepObjs.add(cObj)
    result.trace.steps.add(TraceStep(abandoned: false, edits: @[], objs: stepObjs))
    lastCommit = cOid
    lastTree = parsed.tree

  result.trace.finalCommit = lastCommit
  result.trace.finalTree = lastTree
  result.tipHex = tipHex

proc realGitTraceShape(trace: Trace, repoLabel, tipHex: string): JsonNode =
  var blobs, trees, commits, smallAll, smallBlobs, bytes = 0
  for step in trace.steps:
    for o in step.objs:
      bytes += o.body.len
      if o.body.len <= 2048: inc smallAll
      case o.kind
      of gokBlob:
        inc blobs
        if o.body.len <= 2048: inc smallBlobs
      of gokTree: inc trees
      of gokCommit: inc commits
  let total = blobs + trees + commits
  %*{"source": "real Git commit/tree/blob history from " & repoLabel,
     "tip_commit": tipHex,
     "commits": commits,
     "git_objects": total,
     "blobs": blobs,
     "trees": trees,
     "tree_fraction_of_objects": float(trees) / float(max(1, total)),
     "object_fraction_le_2kib": float(smallAll) / float(max(1, total)),
     "blob_fraction_le_2kib": float(smallBlobs) / float(max(1, blobs)),
     "uncompressed_object_body_bytes": bytes}

proc runRealGitReplay*(scratchDir, repoDir, repoLabel, tipSpec: string,
                       readSamples: int): JsonNode =
  let work = scratchDir / "real_git_replay"
  removeDir(work)
  createDir(work)

  let (trace, tipHex) = loadRealGitTrace(repoDir, work, tipSpec)
  let headPool = headObjects(trace)
  let histPool = historicalObjects(trace)
  var allObjs: seq[TraceObj]
  for step in trace.steps:
    for o in step.objs:
      allObjs.add(o)

  # --- Arm (a): Loose `ext4` Git (`zlib`, temp write -> `fsync` -> `rename` + per-commit `syncDir`) ---
  let looseRepo = work / "loose_real.git"
  discard execCmdEx("git init -q --bare --object-format=sha1 " & quoteShell(looseRepo))
  let looseObjects = looseRepo / "objects"
  var looseFsyncs = 0
  var t0 = getMonoTime()
  for step in trace.steps:
    var dirs = initHashSet[string]()
    for o in step.objs:
      let dir = looseWrite(looseObjects, o.oid, framed(o.kind, o.body), true, looseFsyncs)
      dirs.incl(dir)
    for d in dirs:
      syncDir(d, looseFsyncs)
  let looseWriteMs = msSince(t0)
  writeFile(looseRepo / "refs" / "heads" / "main", tipHex & "\n")
  let (fsckLooseOut, fsckLooseRc) = execCmdEx(
    "git --git-dir=" & quoteShell(looseRepo) & " fsck --full --strict"
  )
  doAssert fsckLooseRc == 0, "loose git fsck failed: " & fsckLooseOut
  let looseDisk = measureDirPhysicalDisk(looseObjects)
  let looseHeadGets = timedLooseReads(looseObjects, headPool, readSamples)
  let looseHistGets = timedLooseReads(looseObjects, histPool, readSamples)
  let looseAllGets = timedLooseReads(looseObjects, allObjs, allObjs.len)
  t0 = getMonoTime()
  discard measureDirPhysicalDisk(looseObjects)
  let looseScanMs = msSince(t0)

  # --- Arm (b): RoCAOS Layer-1 Ring-Free Compressed/Delta Slabs (`postGitObject160`) ---
  let slabDir = work / "slab_real"
  var ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                               maxSegmentBytes = RealGitSegmentBytes)
  let fsyncBase = ds.totalFsyncCalls()
  t0 = getMonoTime()
  for step in trace.steps:
    for o in step.objs:
      let res = ds.postGitObject160(o.kind, o.body)
      doAssert res.ok and res.oid160 == o.oid, "slab postGitObject160 failed: " & res.err
    ds.syncOrdered()
  doAssert ds.pinGitRef160(RealGitBranch, trace.finalCommit)
  ds.syncOrdered()
  let slabWriteMs = msSince(t0)
  let slabFsyncs = ds.totalFsyncCalls() - fsyncBase
  ds.close(writeSnapshot = true)

  let slabDisk = measureDirPhysicalDisk(slabDir)
  let snapBytes = getFileSize(slabDir / IndexSnapshotFileName)

  # Reopen via `index.snap` vs cold WAL replay
  t0 = getMonoTime()
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  let snapReopenMs = msSince(t0)
  doAssert ds.lastRecovery.usedIndexSnapshot
  ds.close()

  removeFile(slabDir / IndexSnapshotFileName)
  t0 = getMonoTime()
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  let coldReopenMs = msSince(t0)
  doAssert not ds.lastRecovery.usedIndexSnapshot
  ds.close(writeSnapshot = true)

  # Reopen from `index.snap` (lazy `pread` mode) and measure HEAD, historical, and all-object GETs
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  doAssert ds.lastRecovery.usedIndexSnapshot

  proc measureStorePool(pool: seq[TraceObj], target: int): JsonNode =
    if target > pool.len:
      for o in pool:
        let warm = ds.getGitObject160(o.oid, countTouch = false)
        doAssert warm.ok and warm.content == o.body
    let sched = if target > pool.len: sampleReads(pool, target) else: pool
    var us = newSeqOfCap[float](sched.len)
    for o in sched:
      let rt0 = getMonoTime()
      let got = ds.getGitObject160(o.oid, countTouch = false)
      us.add(msSince(rt0) * 1000.0)
      doAssert got.ok and got.content == o.body
    latencyJson(us)

  let slabHeadGets = measureStorePool(headPool, readSamples)
  let slabHistGets = measureStorePool(histPool, readSamples)
  let slabAllGets = measureStorePool(allObjs, allObjs.len)

  # Verify exported SHA-1 Pack v2 passes upstream `git index-pack --strict` & `git fsck --full`
  let verifyRepo = work / "slab_pack_verify.git"
  discard execCmdEx("git init -q --bare --object-format=sha1 " & quoteShell(verifyRepo))
  t0 = getMonoTime()
  let packBytes = exportGitObjectsClosureAsPackV2Sha1(ds.store, [trace.finalCommit])
  let packExportMs = msSince(t0)
  ds.close()
  let packFile = verifyRepo / "objects" / "pack" / "pack-real.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packFile, packStr)
  let (idxOut, idxRc) = execCmdEx(
    "git --git-dir=" & quoteShell(verifyRepo) & " index-pack --strict " & quoteShell(packFile)
  )
  doAssert idxRc == 0, "index-pack failed: " & idxOut
  writeFile(verifyRepo / "refs" / "heads" / "main", tipHex & "\n")
  let (fsckPackOut, fsckPackRc) = execCmdEx(
    "git --git-dir=" & quoteShell(verifyRepo) & " fsck --full --strict"
  )
  doAssert fsckPackRc == 0, "pack git fsck failed: " & fsckPackOut

  %*{"trace": realGitTraceShape(trace, repoLabel, tipHex),
     "distinct_head_tree_objects": headPool.len,
     "distinct_historical_only_objects": histPool.len,
     "arms": {
       "a_loose_objects": {
         "disk": {"physical_bytes": looseDisk.physicalBytes,
                  "apparent_bytes": looseDisk.apparentBytes,
                  "inodes": looseDisk.inodeCount,
                  "regular_files": looseDisk.regularFileCount},
         "write_per_commit_batched": {
           "ms": looseWriteMs,
           "commits": trace.steps.len,
           "git_objects": allObjs.len,
           "fsyncs": looseFsyncs,
           "commits_per_s": float(trace.steps.len) / (max(looseWriteMs, 0.001) / 1000.0),
           "objects_per_s": float(allObjs.len) / (max(looseWriteMs, 0.001) / 1000.0)},
         "get_head_objects": looseHeadGets,
         "get_historical_objects": looseHistGets,
         "get_all_objects_once": looseAllGets,
         "reopen": {"full_directory_scan_ms": looseScanMs},
         "git_fsck": "ok"},
       "b_layer1_slabs_no_rings": {
         "disk": {"physical_bytes": slabDisk.physicalBytes,
                  "apparent_bytes": slabDisk.apparentBytes,
                  "inodes": slabDisk.inodeCount,
                  "regular_files": slabDisk.regularFileCount},
         "write_per_commit_batched": {
           "ms": slabWriteMs,
           "commits": trace.steps.len,
           "git_objects": allObjs.len,
           "fsyncs": slabFsyncs,
           "commits_per_s": float(trace.steps.len) / (max(slabWriteMs, 0.001) / 1000.0),
           "objects_per_s": float(allObjs.len) / (max(slabWriteMs, 0.001) / 1000.0)},
         "get_head_objects": slabHeadGets,
         "get_historical_objects": slabHistGets,
         "get_all_objects_once": slabAllGets,
         "reopen": {"index_snap_ms": snapReopenMs,
                    "cold_wal_replay_ms": coldReopenMs,
                    "index_snap_bytes": snapBytes},
         "pack_v2_export": {"bytes": packBytes.len,
                            "export_ms": packExportMs,
                            "git_index_pack_and_fsck": "ok"}}},
     "ratios_loose_over_layer1_slabs": {
       "physical_disk_x": float(looseDisk.physicalBytes) / float(max(1'i64, slabDisk.physicalBytes)),
       "apparent_bytes_x": float(looseDisk.apparentBytes) / float(max(1'i64, slabDisk.apparentBytes)),
       "inodes_x": float(looseDisk.inodeCount) / float(max(1, slabDisk.inodeCount)),
       "write_throughput_x": looseWriteMs / max(0.001, slabWriteMs)}}

proc runCapturedCaosdStoreReplay*(scratchDir, archiveRepoDir, archiveTreeSpec: string,
                                  readSamples: int, batchSize: int = 32): JsonNode =
  ## Materializes a real captured `caosd` runtime `server-repo.git` directory from `archiveRepoDir`
  ## (`git archive <archiveTreeSpec>`), topologically orders all stored SHA-1 `blob`/`tree`/`commit`
  ## objects + `refs/caos/*` pins, and replays them head-to-head through (a) Loose `ext4` Git and
  ## (b) Arm B: RoCAOS Layer-1 ring-free compressed/delta slabs (`postGitObject160`).
  let work = scratchDir / "real_caosd_store_replay"
  removeDir(work)
  createDir(work)
  let srcGit = work / "captured_server_repo.git"
  createDir(srcGit)

  let extractCmd =
    "git -C " & quoteShell(archiveRepoDir) & " archive " & quoteShell(archiveTreeSpec) &
    " | tar -x -C " & quoteShell(srcGit)
  let (extOut, extRc) = execCmdEx(extractCmd)
  doAssert extRc == 0, "extracting captured caosd store failed: " & extOut

  let refLines = runGitCapture(
    srcGit, "for-each-ref --format='%(objectname) %(refname)'"
  ).strip().splitlines()
  var refs: seq[tuple[refName: string, oid: Digest160, hex: string]]
  for line in refLines:
    if line.strip().len == 0: continue
    let parts = line.strip().split(' ')
    doAssert parts.len == 2
    var roid: Digest160
    doAssert parseHexDigest160(parts[0], roid)
    refs.add((parts[1], roid, parts[0]))

  let allMetaLines = runGitCapture(
    srcGit, "cat-file --batch-all-objects --batch-check='%(objectname)'"
  ).strip().splitlines()
  var allHex: seq[string]
  for l in allMetaLines:
    let h = l.strip()
    if h.len > 0: allHex.add(h)

  let pool = loadAllBatchObjects(srcGit, work, allHex)

  # Reachable set from `refs/*` (`refs/caos/req/*`, `refs/caos/res/*`, etc.)
  let reachLines = runGitCapture(srcGit, "rev-list --objects --all").strip().splitlines()
  var pinnedSet = initHashSet[Digest160]()
  for l in reachLines:
    let tok = l.strip().split(' ')[0]
    if tok.len == 40:
      var roid: Digest160
      doAssert parseHexDigest160(tok, roid)
      pinnedSet.incl(roid)

  # Children-before-parents topological order over all blobs, trees, and commits
  var emitted = initHashSet[Digest160]()
  var ordered: seq[TraceObj]
  for h in allHex:
    var oid: Digest160
    doAssert parseHexDigest160(h, oid)
    if pool[oid].kind == gokBlob and oid notin emitted:
      emitted.incl(oid)
      ordered.add(pool[oid])
  for h in allHex:
    var oid: Digest160
    doAssert parseHexDigest160(h, oid)
    if pool[oid].kind == gokTree and oid notin emitted:
      emitTreeClosure(oid, pool, emitted, ordered)
  for h in allHex:
    var oid: Digest160
    doAssert parseHexDigest160(h, oid)
    if pool[oid].kind == gokCommit and oid notin emitted:
      emitted.incl(oid)
      ordered.add(pool[oid])
  doAssert ordered.len == pool.len

  var livePool, unpinnedPool: seq[TraceObj]
  var blobs, trees, commits, smallAll, smallBlobs, rawBytes = 0
  for o in ordered:
    rawBytes += o.body.len
    if o.body.len <= 2048: inc smallAll
    case o.kind
    of gokBlob:
      inc blobs
      if o.body.len <= 2048: inc smallBlobs
    of gokTree: inc trees
    of gokCommit: inc commits
    if o.oid in pinnedSet: livePool.add(o)
    else: unpinnedPool.add(o)

  # --- Arm (a): Loose `ext4` Git (`zlib`, temp write -> `fsync` -> `rename` + batched `syncDir`) ---
  let looseRepo = work / "loose_caosd.git"
  discard execCmdEx("git init -q --bare --object-format=sha1 " & quoteShell(looseRepo))
  let looseObjects = looseRepo / "objects"
  var looseFsyncs = 0
  var t0 = getMonoTime()
  var idx = 0
  while idx < ordered.len:
    let stop = min(ordered.len, idx + batchSize)
    var dirs = initHashSet[string]()
    for j in idx ..< stop:
      let o = ordered[j]
      let d = looseWrite(looseObjects, o.oid, framed(o.kind, o.body), true, looseFsyncs)
      dirs.incl(d)
    for d in dirs:
      syncDir(d, looseFsyncs)
    idx = stop
  for r in refs:
    let refPath = looseRepo / r.refName
    createDir(parentDir(refPath))
    writeFile(refPath, r.hex & "\n")
  let looseWriteMs = msSince(t0)
  let (fsckLOut, fsckLRc) = execCmdEx("git --git-dir=" & quoteShell(looseRepo) & " fsck --full --strict")
  doAssert fsckLRc == 0, "loose caosd git fsck failed: " & fsckLOut

  let looseDiskBeforeGc = measureDirPhysicalDisk(looseObjects)
  let looseSampleTarget = max(readSamples, livePool.len)
  let looseLiveGets = timedLooseReads(looseObjects, livePool, looseSampleTarget + 1)
  let looseUnpinnedGets = timedLooseReads(looseObjects, unpinnedPool, readSamples)
  let looseAllGets = timedLooseReads(looseObjects, ordered, ordered.len)
  t0 = getMonoTime()
  discard measureDirPhysicalDisk(looseObjects)
  let looseScanMs = msSince(t0)

  # Loose mark-and-sweep GC of the unpinned historical objects
  t0 = getMonoTime()
  var looseReclaimed, looseGcFsyncs = 0
  for kind, fan in walkDir(looseObjects):
    if kind == pcDir and fan.lastPathPart.len == 2:
      var dirty = false
      for fkind, file in walkDir(fan):
        if fkind == pcFile:
          let hex = fan.lastPathPart & file.lastPathPart
          var foid: Digest160
          if parseHexDigest160(hex, foid) and foid notin pinnedSet:
            removeFile(file)
            inc looseReclaimed
            dirty = true
      if dirty:
        syncDir(fan, looseGcFsyncs)
  let looseGcMs = msSince(t0)
  let looseDiskAfterGc = measureDirPhysicalDisk(looseObjects)
  let (fsckL2Out, fsckL2Rc) = execCmdEx("git --git-dir=" & quoteShell(looseRepo) & " fsck --full --strict")
  doAssert fsckL2Rc == 0, "post-GC loose caosd git fsck failed: " & fsckL2Out

  # --- Arm (b): RoCAOS Layer-1 Ring-Free Compressed/Delta Slabs (`postGitObject160`) ---
  let slabDir = work / "slab_caosd"
  var ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                               maxSegmentBytes = RealGitSegmentBytes)
  let fsyncBase = ds.totalFsyncCalls()
  t0 = getMonoTime()
  idx = 0
  while idx < ordered.len:
    let stop = min(ordered.len, idx + batchSize)
    for j in idx ..< stop:
      let o = ordered[j]
      let res = ds.postGitObject160(o.kind, o.body)
      doAssert res.ok and res.oid160 == o.oid, "slab caosd post failed: " & res.err
    ds.syncOrdered()
    idx = stop
  for r in refs:
    doAssert ds.pinGitRef160(r.refName, r.oid), "pinGitRef160 failed for " & r.refName
  ds.syncOrdered()
  let slabWriteMs = msSince(t0)
  let slabFsyncs = ds.totalFsyncCalls() - fsyncBase
  ds.close(writeSnapshot = true)

  let slabDiskBeforeGc = measureDirPhysicalDisk(slabDir)
  let snapBytes = getFileSize(slabDir / IndexSnapshotFileName)

  # Reopen via `index.snap` vs cold WAL replay
  t0 = getMonoTime()
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  let snapReopenMs = msSince(t0)
  doAssert ds.lastRecovery.usedIndexSnapshot
  ds.close()

  removeFile(slabDir / IndexSnapshotFileName)
  t0 = getMonoTime()
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  let coldReopenMs = msSince(t0)
  doAssert not ds.lastRecovery.usedIndexSnapshot
  ds.close(writeSnapshot = true)

  # Reopen from `index.snap` and measure 5,000 live-ref GETs + 5,000 unpinned historical GETs
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  doAssert ds.lastRecovery.usedIndexSnapshot

  proc measureCaosdPool(pool: seq[TraceObj], target: int): JsonNode =
    for o in pool:
      let warm = ds.getGitObject160(o.oid, countTouch = false)
      doAssert warm.ok and warm.content == o.body
    let sched = sampleReads(pool, max(target, pool.len))
    var us = newSeqOfCap[float](sched.len)
    for o in sched:
      let rt0 = getMonoTime()
      let got = ds.getGitObject160(o.oid, countTouch = false)
      us.add(msSince(rt0) * 1000.0)
      doAssert got.ok and got.content == o.body
    latencyJson(us)

  let slabLiveGets = measureCaosdPool(livePool, looseSampleTarget + 1)
  let slabUnpinnedGets = measureCaosdPool(unpinnedPool, readSamples)
  let slabAllGets = measureCaosdPool(ordered, ordered.len)

  # Two-stage GC + sparse compaction of unpinned historical objects (`refs/caos/{req,res}/*` roots!)
  t0 = getMonoTime()
  let stage1Tombstoned = ds.sweepGcStage1Tombstone()
  ds.syncOrdered()
  ds.advanceEpoch()
  ds.advanceEpoch()
  let stage2Reclaimed = ds.sweepGcStage2Reclaim()
  ds.syncOrdered()
  let compStats = ds.compactSparseSegments(0.25)
  ds.syncOrdered()
  let slabGcTotalMs = msSince(t0)
  ds.close(writeSnapshot = true)
  let slabDiskAfterGc = measureDirPhysicalDisk(slabDir)

  # Verify all 5,013 `refs/caos/*`-pinned objects still read back bit-identically after GC + reopen!
  ds = openRoCaosDiskStore(slabDir, graceEpochs = 2, syncEveryCommit = false,
                           maxSegmentBytes = RealGitSegmentBytes)
  for o in livePool:
    let got = ds.getGitObject160(o.oid, countTouch = false)
    doAssert got.ok and got.content == o.body, "pinned caosd object lost after GC!"
  var rootOids: seq[Digest160]
  for r in refs: rootOids.add(r.oid)
  t0 = getMonoTime()
  let packBytes = exportGitObjectsClosureAsPackV2Sha1(ds.store, rootOids)
  let packExportMs = msSince(t0)
  ds.close()

  let verifyRepo = work / "slab_caosd_pack_verify.git"
  discard execCmdEx("git init -q --bare --object-format=sha1 " & quoteShell(verifyRepo))
  let packFile = verifyRepo / "objects" / "pack" / "pack-caosd.pack"
  var packStr = newString(packBytes.len)
  for i, b in packBytes: packStr[i] = char(b)
  writeFile(packFile, packStr)
  let (idxOut, idxRc) = execCmdEx(
    "git --git-dir=" & quoteShell(verifyRepo) & " index-pack --strict " & quoteShell(packFile)
  )
  doAssert idxRc == 0, "caosd pack index-pack failed: " & idxOut
  for r in refs:
    let rp = verifyRepo / r.refName
    createDir(parentDir(rp))
    writeFile(rp, r.hex & "\n")
  let (fsckPOut, fsckPRc) = execCmdEx(
    "git --git-dir=" & quoteShell(verifyRepo) & " fsck --full --strict"
  )
  doAssert fsckPRc == 0, "caosd pack git fsck failed: " & fsckPOut

  %*{"dataset": {
       "source": "captured caosd runtime server-repo.git from softmax-universe/caos (" & archiveTreeSpec & ")",
       "batch_size_objects": batchSize,
       "refs_caos_count": refs.len,
       "git_objects": ordered.len,
       "blobs": blobs,
       "trees": trees,
       "commits": commits,
       "pinned_live_objects": livePool.len,
       "unpinned_historical_objects": unpinnedPool.len,
       "tree_fraction_of_objects": float(trees) / float(max(1, ordered.len)),
       "object_fraction_le_2kib": float(smallAll) / float(max(1, ordered.len)),
       "blob_fraction_le_2kib": float(smallBlobs) / float(max(1, blobs)),
       "uncompressed_object_body_bytes": rawBytes},
     "arms": {
       "a_loose_objects": {
         "disk_before_gc": {"physical_bytes": looseDiskBeforeGc.physicalBytes,
                            "apparent_bytes": looseDiskBeforeGc.apparentBytes,
                            "inodes": looseDiskBeforeGc.inodeCount,
                            "regular_files": looseDiskBeforeGc.regularFileCount},
         "disk_after_gc": {"physical_bytes": looseDiskAfterGc.physicalBytes,
                           "apparent_bytes": looseDiskAfterGc.apparentBytes,
                           "inodes": looseDiskAfterGc.inodeCount,
                           "regular_files": looseDiskAfterGc.regularFileCount},
         "write_batched_32": {
           "ms": looseWriteMs,
           "git_objects": ordered.len,
           "fsyncs": looseFsyncs,
           "objects_per_s": float(ordered.len) / (max(looseWriteMs, 0.001) / 1000.0)},
         "get_pinned_live_objects": looseLiveGets,
         "get_unpinned_historical_objects": looseUnpinnedGets,
         "get_all_objects_once": looseAllGets,
         "reopen": {"full_directory_scan_ms": looseScanMs},
         "gc": {"total_ms": looseGcMs, "reclaimed_objects": looseReclaimed},
         "git_fsck": "ok"},
       "b_layer1_slabs_no_rings": {
         "disk_before_gc": {"physical_bytes": slabDiskBeforeGc.physicalBytes,
                            "apparent_bytes": slabDiskBeforeGc.apparentBytes,
                            "inodes": slabDiskBeforeGc.inodeCount,
                            "regular_files": slabDiskBeforeGc.regularFileCount},
         "disk_after_gc": {"physical_bytes": slabDiskAfterGc.physicalBytes,
                           "apparent_bytes": slabDiskAfterGc.apparentBytes,
                           "inodes": slabDiskAfterGc.inodeCount,
                           "regular_files": slabDiskAfterGc.regularFileCount},
         "write_batched_32": {
           "ms": slabWriteMs,
           "git_objects": ordered.len,
           "fsyncs": slabFsyncs,
           "objects_per_s": float(ordered.len) / (max(slabWriteMs, 0.001) / 1000.0)},
         "get_pinned_live_objects": slabLiveGets,
         "get_unpinned_historical_objects": slabUnpinnedGets,
         "get_all_objects_once": slabAllGets,
         "reopen": {"index_snap_ms": snapReopenMs,
                    "cold_wal_replay_ms": coldReopenMs,
                    "index_snap_bytes": snapBytes},
         "gc": {"total_ms": slabGcTotalMs,
                "stage1_tombstoned": stage1Tombstoned,
                "stage2_reclaimed": stage2Reclaimed,
                "segments_compacted": compStats.segmentsCompacted,
                "records_evacuated": compStats.recordsEvacuated},
         "pack_v2_export": {"bytes": packBytes.len,
                            "export_ms": packExportMs,
                            "git_index_pack_and_fsck": "ok"}}},
     "ratios_loose_over_layer1_slabs": {
       "physical_disk_x": float(looseDiskBeforeGc.physicalBytes) / float(max(1'i64, slabDiskBeforeGc.physicalBytes)),
       "apparent_bytes_x": float(looseDiskBeforeGc.apparentBytes) / float(max(1'i64, slabDiskBeforeGc.apparentBytes)),
       "inodes_x": float(looseDiskBeforeGc.inodeCount) / float(max(1, slabDiskBeforeGc.inodeCount)),
       "write_throughput_x": looseWriteMs / max(0.001, slabWriteMs),
       "gc_speedup_x": looseGcMs / max(0.001, slabGcTotalMs)}}

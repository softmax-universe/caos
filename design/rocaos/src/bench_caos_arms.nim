## The four replay arms of `bench_caos_replay.nim`. All of them replay the same `Trace`.

import std/[json, monotimes, os, osproc, posix, sets, strutils, tables]
import ./[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk,
          bench_caos_trace]

const
  SealEvery* = 16      ## Steps between ring seals (arm c) and Git boundary exports (arm d)
  SegmentBytes = 32'i64 * 1024
  Branch = "refs/heads/main"

type
  ArmConfig* = object
    workDir*: string
    unbatchedSteps*: int
    readSamples*: int
  RingState = object
    liquid: LiquidRing16
    solid: SolidSisRing1024
    pending: Table[string, tuple[had: bool, before, after: Digest256]]
    fd: cint
    cpuMs, ioMs: float
    fsyncs, bytes, seals: int

proc openStore(dir: string, syncEvery = false): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 2, syncEveryCommit = syncEvery,
                      maxSegmentBytes = SegmentBytes)

proc runGit(args: string) =
  let (output, rc) = execCmdEx("git " & args)
  doAssert rc == 0, "git " & args & " failed: " & output

proc diskJson(dir: string): JsonNode =
  let d = measureDirPhysicalDisk(dir)
  %*{"physical_bytes": d.physicalBytes, "apparent_bytes": d.apparentBytes,
     "inodes": d.inodeCount, "regular_files": d.regularFileCount}

proc postObj(ds: RoCaosDiskStore, o: TraceObj) =
  let res = ds.postGitObject160(o.kind, o.body)
  doAssert res.ok, "post failed: " & res.err
  doAssert res.oid160 == o.oid, "SHA-1 id mismatch"

proc timedStoreReads(ds: RoCaosDiskStore, pool: seq[TraceObj], targetSamples = 0): JsonNode =
  let schedule =
    if targetSamples > pool.len:
      # Warm distinct objects once so multi-read p50/p95/p99 reflects warm page/delta-base state.
      for o in pool:
        let warm = ds.getGitObject160(o.oid, countTouch = false)
        doAssert warm.ok and warm.content == o.body, "GET warmup mismatch"
      sampleReads(pool, targetSamples)
    else:
      pool
  var us: seq[float]
  for o in schedule:
    let t0 = getMonoTime()
    let got = ds.getGitObject160(o.oid, countTouch = false)
    us.add(msSince(t0) * 1000.0)
    doAssert got.ok and got.content == o.body, "GET mismatch"
  latencyJson(us)

proc reopenTimings(dir: string): tuple[snapMs, coldMs: float, snapBytes: int64] =
  ## The store must have been closed with a snapshot.
  result.snapBytes = getFileSize(dir / IndexSnapshotFileName)
  var t0 = getMonoTime()
  var ds = openStore(dir)
  result.snapMs = msSince(t0)
  doAssert ds.lastRecovery.usedIndexSnapshot
  ds.close()
  removeFile(dir / IndexSnapshotFileName)
  t0 = getMonoTime()
  ds = openStore(dir)
  result.coldMs = msSince(t0)
  doAssert not ds.lastRecovery.usedIndexSnapshot
  ds.close(writeSnapshot = true)

proc storeGc(dir: string, reads: seq[TraceObj]): JsonNode =
  let beforeDisk = diskJson(dir)
  var ds = openStore(dir)
  var t0 = getMonoTime()
  let tombstoned = ds.sweepGcStage1Tombstone()
  ds.syncOrdered()
  let stage1Ms = msSince(t0)
  ds.advanceEpoch()
  ds.advanceEpoch()
  t0 = getMonoTime()
  let reclaimed = ds.sweepGcStage2Reclaim()
  ds.syncOrdered()
  let stage2Ms = msSince(t0)
  t0 = getMonoTime()
  let stats = ds.compactSparseSegments(0.75)
  ds.syncOrdered()
  let compactMs = msSince(t0)
  ds.close(writeSnapshot = true)
  ds = openStore(dir)
  discard timedStoreReads(ds, reads) # every head object survived
  ds.close()
  %*{"stage1_ms": stage1Ms, "stage1_tombstoned": tombstoned,
     "stage2_ms": stage2Ms, "stage2_reclaimed": reclaimed,
     "compaction_ms": compactMs, "segments_compacted": stats.segmentsCompacted,
     "records_evacuated": stats.recordsEvacuated,
     "bytes_reclaimed": stats.bytesReclaimedOnDisk,
     "store_before_gc_disk": beforeDisk, "store_after_gc_disk": diskJson(dir)}

proc throughputJson(ms: float, objects, edits, fsyncs: int): JsonNode =
  let secs = max(ms, 0.001) / 1000.0
  %*{"ms": ms, "git_objects": objects, "logical_file_writes": edits, "fsyncs": fsyncs,
     "logical_writes_per_s": float(edits) / secs}

# ---------------------------------------------------------------------------
# Arm (a): loose objects
# ---------------------------------------------------------------------------

proc looseReplay(repo: string, trace: Trace, nSteps: int, batched: bool): JsonNode =
  runGit("init -q --bare --object-format=sha1 " & quoteShell(repo))
  let objects = repo / "objects"
  var fsyncs, count, edits = 0
  let t0 = getMonoTime()
  for i in 0 ..< nSteps:
    var dirs = initHashSet[string]()
    for o in trace.steps[i].objs:
      let dir = looseWrite(objects, o.oid, framed(o.kind, o.body), true, fsyncs)
      inc count
      if batched: dirs.incl(dir)
      else: syncDir(dir, fsyncs)
    for dir in dirs:
      syncDir(dir, fsyncs)
    edits += trace.steps[i].edits.len
  throughputJson(msSince(t0), count, edits, fsyncs)

proc looseMark(objects: string, root: Digest160): HashSet[string] =
  result = initHashSet[string]()
  var stack = @[root]
  while stack.len > 0:
    let oid = stack.pop()
    let path = loosePath(objects, oid)
    if path in result:
      continue
    result.incl(path)
    let raw = looseRead(objects, oid)
    var pos = 0
    while raw[pos] != 0'u8: inc pos
    inc pos
    if raw[0] == byte(ord('c')):
      var text = newString(raw.len - pos)
      for i in pos ..< raw.len: text[i - pos] = char(raw[i])
      for line in text.split('\n'):
        if line.len == 0:
          break
        let parts = line.split(' ')
        if parts[0] in ["tree", "parent"]:
          var next: Digest160
          doAssert parseHexDigest160(parts[1], next)
          stack.add(next)
    elif raw[0] == byte(ord('t')):
      while pos < raw.len:
        let gitlink = raw[pos] == byte(ord('1')) and raw[pos + 1] == byte(ord('6'))
        while raw[pos] != 0'u8: inc pos
        var child: Digest160
        for i in 0 ..< 20: child[i] = raw[pos + 1 + i]
        pos += 21
        if not gitlink:
          stack.add(child)

proc timedLooseReads*(objects: string, pool: seq[TraceObj], targetSamples: int): JsonNode =
  let schedule =
    if targetSamples > pool.len:
      for o in pool:
        let warm = looseRead(objects, o.oid)
        doAssert warm == framed(o.kind, o.body), "GET warmup mismatch"
      sampleReads(pool, targetSamples)
    else:
      pool
  var us: seq[float]
  for o in schedule:
    let t0 = getMonoTime()
    let raw = looseRead(objects, o.oid)
    us.add(msSince(t0) * 1000.0)
    doAssert raw == framed(o.kind, o.body), "GET mismatch"
  latencyJson(us)

proc runLooseArm*(cfg: ArmConfig, trace: Trace, reads: seq[TraceObj]): JsonNode =
  let repo = cfg.workDir / "loose.git"
  let batched = looseReplay(repo, trace, trace.steps.len, true)
  let unbatched = looseReplay(cfg.workDir / "loose_unbatched.git", trace, cfg.unbatchedSteps, false)
  let objects = repo / "objects"
  writeFile(repo / "refs" / "heads" / "main", digest160ToHex(trace.finalCommit) & "\n")
  runGit("--git-dir=" & quoteShell(repo) & " fsck --full --strict")
  let disk = diskJson(objects)
  let histPool = historicalObjects(trace)
  let gets = timedLooseReads(objects, reads, cfg.readSamples)
  let histGets = timedLooseReads(objects, histPool, cfg.readSamples)
  var t0 = getMonoTime()
  discard measureDirPhysicalDisk(objects)
  let scanMs = msSince(t0)
  t0 = getMonoTime()
  let marked = looseMark(objects, trace.finalCommit)
  let markMs = msSince(t0)
  t0 = getMonoTime()
  var removed, gcFsyncs = 0
  for kind, fan in walkDir(objects):
    if kind == pcDir:
      var dirty = false
      for fkind, file in walkDir(fan):
        if fkind == pcFile and file notin marked:
          removeFile(file)
          inc removed
          dirty = true
      if dirty:
        syncDir(fan, gcFsyncs)
  let sweepMs = msSince(t0)
  runGit("--git-dir=" & quoteShell(repo) & " fsck --full --strict")
  %*{"disk": disk, "write_batched": batched, "write_unbatched": unbatched,
     "get": gets, "get_historical": histGets,
     "reopen": {"full_directory_scan_ms": scanMs,
                "note": "a loose store needs no index at open; the scan is the cost of enumerating it"},
     "gc": {"stage1_ms": markMs, "stage2_ms": sweepMs, "stage2_reclaimed": removed,
            "after_gc_disk": diskJson(objects), "note": "plain mark and sweep; no compaction"},
     "git_fsck": "ok"}

# ---------------------------------------------------------------------------
# Arms (b) and (c): Layer 1 slabs, without and with ring accumulators
# ---------------------------------------------------------------------------

proc initRing(path: string): RingState =
  result.liquid = initLiquidRing16(rmkCunningham65521)
  result.solid = initSolidSisRing1024(rmkCunningham65521)
  result.pending = initTable[string, tuple[had: bool, before, after: Digest256]]()
  result.fd = openAppend(path)

proc applyEdits(ring: var RingState, trace: Trace, step: TraceStep) =
  let t0 = getMonoTime()
  # An abandoned attempt forks the 64-byte liquid state and is never sealed.
  var fork = ring.liquid
  for e in step.edits:
    let path = trace.paths[e.fileId]
    let had = e.prevBody.len > 0
    if had:
      fork.removeEntry(path, widenOid160(e.prevOid))
    fork.addEntry(path, widenOid160(e.oid))
    if not step.abandoned:
      if path notin ring.pending:
        ring.pending[path] = (had, widenOid160(e.prevOid), widenOid160(e.oid))
      else:
        ring.pending[path].after = widenOid160(e.oid)
  if not step.abandoned:
    ring.liquid = fork
  ring.cpuMs += msSince(t0)

proc logLiquid(ring: var RingState) =
  let t0 = getMonoTime()
  var buf: seq[byte]
  for lane in ring.liquid.lanes:
    for shift in [24, 16, 8, 0]:
      buf.add(byte((lane shr shift) and 0xFF'u32))
  appendSync(ring.fd, buf)
  ring.bytes += buf.len
  fsyncFd(ring.fd, ring.fsyncs)
  ring.ioMs += msSince(t0)

proc seal(ring: var RingState) =
  var t0 = getMonoTime()
  var diffs: seq[RingDiffItem]
  for key, p in ring.pending:
    if p.had and p.before == p.after:
      continue
    if p.had:
      diffs.add(RingDiffItem(key: key, sign: -1, valueDigest: p.before))
    diffs.add(RingDiffItem(key: key, sign: 1, valueDigest: p.after))
  ring.solid.applyNetDiffsToSolid(diffs)
  ring.pending.clear()
  doAssert projectSolidToLiquid(ring.solid).lanes == ring.liquid.lanes, "two-gear mismatch"
  let image = serializeSolidRing(ring.solid)
  ring.cpuMs += msSince(t0)
  t0 = getMonoTime()
  appendSync(ring.fd, image)
  ring.bytes += image.len
  fsyncFd(ring.fd, ring.fsyncs)
  ring.ioMs += msSince(t0)
  inc ring.seals

proc slabReplay(dir: string, trace: Trace, nSteps: int, batched, rings: bool): JsonNode =
  createDir(dir)
  var ds = openStore(dir / "store", syncEvery = not batched)
  var ring: RingState
  if rings:
    ring = initRing(dir / "ring.log")
  let base = ds.totalFsyncCalls()
  var count, edits, mainSteps = 0
  let t0 = getMonoTime()
  for i in 0 ..< nSteps:
    let step = trace.steps[i]
    for o in step.objs:
      ds.postObj(o)
      inc count
    edits += step.edits.len
    if batched:
      ds.syncOrdered()
    if rings:
      ring.applyEdits(trace, step)
      ring.logLiquid()
      if not step.abandoned:
        inc mainSteps
        if mainSteps mod SealEvery == 0:
          ring.seal()
  if rings:
    ring.seal()
  let ms = msSince(t0)
  result = throughputJson(ms, count, edits, ds.totalFsyncCalls() - base + ring.fsyncs)
  if rings:
    result["ring"] = %*{"cpu_ms": ring.cpuMs, "log_io_ms": ring.ioMs, "log_bytes": ring.bytes,
                        "log_fsyncs": ring.fsyncs, "seals": ring.seals}
    discard posix.close(ring.fd)
  if nSteps == trace.steps.len:
    doAssert ds.pinGitRef160(Branch, trace.finalCommit)
    ds.syncOrdered()
    ds.close(writeSnapshot = true)
  else:
    ds.close()

proc runSlabArm*(cfg: ArmConfig, trace: Trace, reads: seq[TraceObj], rings: bool): JsonNode =
  let name = if rings: "slabs_rings" else: "slabs"
  let armDir = cfg.workDir / name
  let storeDir = armDir / "store"
  let batched = slabReplay(armDir, trace, trace.steps.len, true, rings)
  let unbatched = slabReplay(cfg.workDir / (name & "_unbatched"), trace,
                             cfg.unbatchedSteps, false, rings)
  let disk = diskJson(armDir)
  let reopen = reopenTimings(storeDir)
  let histPool = historicalObjects(trace)
  var ds = openStore(storeDir)
  let gets = timedStoreReads(ds, reads, cfg.readSamples)
  let histGets = timedStoreReads(ds, histPool, cfg.readSamples)
  ds.close()
  %*{"disk": disk, "write_batched": batched, "write_unbatched": unbatched,
     "get": gets, "get_historical": histGets,
     "reopen": {"index_snap_ms": reopen.snapMs, "cold_wal_replay_ms": reopen.coldMs,
                "index_snap_bytes": reopen.snapBytes},
     "gc": storeGc(storeDir, reads)}

# ---------------------------------------------------------------------------
# Arm (d): 64-byte rotary cell stream, canonical Git trees only at sealed boundaries
#
# `stream.log` is a benchmark-local log, record = flags | fileId | cellCount | cells (or a
# 20-byte blob id for spilled bodies) | 16-byte SHA-256 tag. It has no WAL or torn-tail repair.
# Intermediate trees and commits are NOT retained (historical reconstruction is milestone 4b).
# ---------------------------------------------------------------------------

const
  FlagRef = 1'u8
  FlagAbandoned = 2'u8

type StreamStats = object
  cellCommits, deltaCommits, spills, cells, checkpoints, fsyncs, bytes, exportedObjects: int
  exportMs: float

proc encodeEdit(ds: RoCaosDiskStore, e: TraceEdit, abandoned: bool, depth: var int,
                stats: var StreamStats): seq[byte] =
  let coords: ArgTreeCoords5 = [uint8(e.fileId mod 83), uint8(e.fileId div 83), 0'u8, 0'u8, 1'u8]
  var ip: OverlayIPv6
  var cells: seq[RoCaosCell]
  var delta: seq[byte]
  if e.body.len <= MaxArgTreeInlineBytes:
    cells = @[makeArgTreeInlineCell(uvPut, 1'u32, e.body, coords)]
    depth = 0
  else:
    if e.prevBody.len > 0 and depth < MaxGitDeltaChainDepth:
      delta = createGitDelta(e.prevBody, e.body)
    if delta.len >= 2 and delta.len <= MaxInlineGitRefDeltaBytes and delta.len + 32 < e.body.len:
      cells = encodeGitRefDeltaCommit(1'u32, widenOid160(e.prevOid), delta, ip, coords)
      inc depth
      inc stats.deltaCommits
    elif e.body.len <= MaxSinglePacketPayloadBytes:
      cells = encodeSinglePacketCommit(uvPut, 1'u32, e.body, ip, coords)
      depth = 0
    else:
      ds.postObj(TraceObj(kind: gokBlob, oid: e.oid, body: e.body))
      # The log names this blob, so it has to be a GC root.
      doAssert ds.pinGitRef160("refs/stream/" & digest160ToHex(e.oid), e.oid)
      depth = 0
      inc stats.spills
  var flags = if abandoned: FlagAbandoned else: 0'u8
  if cells.len == 0:
    flags = flags or FlagRef
  else:
    inc stats.cellCommits
    stats.cells += cells.len
  result = @[flags, byte(e.fileId shr 8), byte(e.fileId and 0xFF),
             byte(cells.len shr 8), byte(cells.len and 0xFF)]
  if cells.len == 0:
    for b in e.oid: result.add(b)
  else:
    for cell in cells:
      for ch in cell: result.add(byte(ord(ch)))
  let tag = sha256Digest(result)
  for i in 0 ..< 16: result.add(tag[i])

proc replayStream(ds: RoCaosDiskStore, log: seq[byte], nFiles: int): seq[seq[byte]] =
  ## Rebuilds the head body of every file from the cell stream.
  result = newSeq[seq[byte]](nFiles)
  var pos = 0
  while pos < log.len:
    let start = pos
    let flags = log[pos]
    let fileId = int(log[pos + 1]) * 256 + int(log[pos + 2])
    let nCells = int(log[pos + 3]) * 256 + int(log[pos + 4])
    pos += 5
    var body: seq[byte]
    var cells = newSeq[RoCaosCell](nCells)
    var refOid: Digest160
    if (flags and FlagRef) != 0'u8:
      for i in 0 ..< 20: refOid[i] = log[pos + i]
      pos += 20
    else:
      for c in 0 ..< nCells:
        for i in 0 ..< CellBytes:
          cells[c][i] = char(log[pos + i])
        pos += CellBytes
    let tag = sha256Digest(log[start ..< pos])
    for i in 0 ..< 16:
      doAssert log[pos + i] == tag[i], "stream record tag mismatch"
    pos += 16
    if (flags and FlagAbandoned) != 0'u8:
      continue
    if (flags and FlagRef) != 0'u8:
      let got = ds.getGitObject160(refOid, countTouch = false)
      doAssert got.ok, "spilled blob missing"
      body = got.content
    else:
      let scan = scanAndUnpackCells(cells)
      doAssert scan.commits.len == 1 and scan.commits[0].hasPlainPayload, "bad cell record"
      if scan.commits[0].headInfo.verb == uvDeltaPut:
        var baseOid: Digest256
        var delta: seq[byte]
        doAssert decodeGitRefDeltaPayload(scan.commits[0].payload, baseOid, delta)
        doAssert narrowOid160(baseOid) == oidOf(gokBlob, result[fileId]), "delta base mismatch"
        doAssert applyGitDelta(result[fileId], delta, body), "delta apply failed"
      else:
        body = scan.commits[0].payload
    result[fileId] = body

proc streamReplay(dir: string, trace: Trace, links: seq[seq[Gitlink]], nSteps: int,
                  batched: bool): tuple[json: JsonNode, head: Digest160] =
  createDir(dir)
  var ds = openStore(dir / "store", syncEvery = not batched)
  let fd = openAppend(dir / "stream.log")
  var stats: StreamStats
  var bodies = newSeq[seq[byte]](trace.paths.len)
  var oids = newSeq[Digest160](trace.paths.len)
  var depths = newSeq[int](trace.paths.len)
  var posted = initHashSet[Digest160]()
  var parent: Digest160
  var mainSteps, edits, sinceSeal = 0
  let base = ds.totalFsyncCalls()

  proc checkpoint(stepIdx: int) =
    let tExport = getMonoTime()
    var objs: seq[TraceObj]
    for i, body in bodies:
      let oid = oids[i]
      if oid notin posted:
        posted.incl(oid)
        objs.add(TraceObj(kind: gokBlob, oid: oid, body: body))
    let tree = buildRootTree(trace.paths, oids, links[stepIdx], objs, posted)
    parent = emitCommit(tree, parent, stats.checkpoints > 0, stats.checkpoints, objs, posted)
    for o in objs:
      ds.postObj(o)
    doAssert ds.pinGitRef160(Branch, parent)
    ds.syncOrdered()
    if stepIdx == trace.steps.high:
      doAssert tree == trace.finalTree, "boundary export differs from the trace's final root tree"
    stats.exportedObjects += objs.len
    stats.exportMs += msSince(tExport)
    inc stats.checkpoints
    sinceSeal = 0

  let t0 = getMonoTime()
  for i in 0 ..< nSteps:
    let step = trace.steps[i]
    var buf: seq[byte]
    for e in step.edits:
      var depth = depths[e.fileId]
      let rec = ds.encodeEdit(e, step.abandoned, depth, stats)
      if not step.abandoned:
        depths[e.fileId] = depth
        bodies[e.fileId] = e.body
        oids[e.fileId] = e.oid
      stats.bytes += rec.len
      if batched:
        buf.add(rec)
      else:
        appendSync(fd, rec)
        fsyncFd(fd, stats.fsyncs)
    edits += step.edits.len
    if batched:
      ds.syncOrdered() # spilled blobs become durable before the records that name them
      appendSync(fd, buf)
      fsyncFd(fd, stats.fsyncs)
    if not step.abandoned:
      inc mainSteps
      inc sinceSeal
      if mainSteps mod SealEvery == 0:
        checkpoint(i)
  if nSteps == trace.steps.len and sinceSeal > 0:
    checkpoint(trace.steps.high)
  result.head = parent
  let ms = msSince(t0)
  result.json = throughputJson(ms, stats.exportedObjects, edits,
                               ds.totalFsyncCalls() - base + stats.fsyncs)
  result.json["stream"] = %*{
    "cell_commits": stats.cellCommits, "delta_commits": stats.deltaCommits,
    "spilled_blobs": stats.spills, "cells": stats.cells, "log_bytes": stats.bytes,
    "checkpoints": stats.checkpoints, "boundary_export_ms": stats.exportMs}
  discard posix.close(fd)
  ds.close(writeSnapshot = true)

proc runStreamArm*(cfg: ArmConfig, trace: Trace, links: seq[seq[Gitlink]],
                   reads: seq[TraceObj]): JsonNode =
  let armDir = cfg.workDir / "stream"
  let storeDir = armDir / "store"
  let batched = streamReplay(armDir, trace, links, trace.steps.len, true)
  let unbatched = streamReplay(cfg.workDir / "stream_unbatched", trace, links,
                               cfg.unbatchedSteps, false)
  let disk = diskJson(armDir)

  # Boundary export must be a valid Git pack on its own.
  let repo = cfg.workDir / "stream_export.git"
  runGit("init -q --bare --object-format=sha1 " & quoteShell(repo))
  var t0 = getMonoTime()
  var ds = openStore(storeDir)
  let pack = exportGitObjectsClosureAsPackV2Sha1(ds.store, [batched.head])
  let packMs = msSince(t0)
  ds.close()
  let packPath = repo / "objects" / "pack" / "pack-bench.pack"
  var text = newString(pack.len)
  for i, b in pack: text[i] = char(b)
  writeFile(packPath, text)
  runGit("--git-dir=" & quoteShell(repo) & " index-pack --strict " & quoteShell(packPath))
  writeFile(repo / "refs" / "heads" / "main", digest160ToHex(batched.head) & "\n")
  runGit("--git-dir=" & quoteShell(repo) & " fsck --full")

  let reopen = reopenTimings(storeDir)
  t0 = getMonoTime()
  ds = openStore(storeDir)
  let heads = replayStream(ds, toBytes(readFile(armDir / "stream.log")), trace.paths.len)
  let streamReopenMs = msSince(t0)
  var live = initHashSet[Digest160]()
  for body in heads:
    live.incl(oidOf(gokBlob, body))
  for o in reads:
    if o.kind == gokBlob:
      doAssert o.oid in live, "stream replay lost a head blob"
  let gets = timedStoreReads(ds, reads, cfg.readSamples)
  ds.close()
  let gc = storeGc(storeDir, reads)
  ds = openStore(storeDir) # the stream must still replay once GC has run
  doAssert replayStream(ds, toBytes(readFile(armDir / "stream.log")), trace.paths.len) == heads
  ds.close()
  %*{"disk": disk, "write_batched": batched.json, "write_unbatched": unbatched.json, "get": gets,
     "reopen": {"index_snap_ms": reopen.snapMs, "cold_wal_replay_ms": reopen.coldMs,
                "index_snap_bytes": reopen.snapBytes,
                "index_snap_plus_stream_replay_ms": streamReopenMs},
     "boundary_pack": {"bytes": pack.len, "export_ms": packMs, "git_index_pack_and_fsck": "ok"},
     "gc": gc,
     "history_retained": "sealed checkpoints only; intermediate step trees are not Git-addressable"}

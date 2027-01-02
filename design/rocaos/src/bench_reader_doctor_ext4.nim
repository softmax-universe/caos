## Physical Linux `ext4` benchmark for Wave 8.1/8.2:
##   1. 100,000 cold-tiered objects (`overlay = 0`, 300 opens/arm) across 16 MiB, 1 MiB, and
##      64 KiB slab segments: `openSnapshotReader` p50/p95/p99 latency + `/proc/self/fd` counts
##      (writer, +1 reader, +8 concurrent readers, post-close leak).
##   2. Active writer durable `WriteBatch` commit latency (`p50/p95/p99` us) alone vs beside a
##      concurrent `openLockFreeReader` + `doctor(fullScrub = true)` loop (`rocaos doctor` CLI)
##      and beside a concurrent `openSnapshotReader` + `doctor(fullScrub = true)` loop
##      (`GET /admin/doctor`). Strictly `<= 2` active OS threads (`OMP_NUM_THREADS=2`).
##
## Build:
##   nim c --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release \
##     src/bench_reader_doctor_ext4.nim

import std/[algorithm, json, locks, monotimes, os, posix, strformat, strutils, tables, times]
import ./[rocaos_crypto, rocaos_store, rocaos_disk, rocaos_reader]

proc raiseSoftNofile(target: int) =
  var rl: RLimit
  if getrlimit(RLIMIT_NOFILE, rl) == 0 and int(rl.rlim_cur) < target:
    rl.rlim_cur = min(rl.rlim_max, typeof(rl.rlim_max)(target))
    discard setrlimit(RLIMIT_NOFILE, rl)

proc micros(since: MonoTime): float =
  float(inNanoseconds(getMonoTime() - since)) / 1000.0

proc pct(samples: var seq[float], p: float): float =
  doAssert samples.len > 0
  samples.sort()
  samples[min(samples.high, int(p * float(samples.len)))]

proc countOpenFds(): int =
  ## Subtract 1 for the `walkDir("/proc/self/fd")` `opendir` descriptor itself.
  var n = 0
  for _ in walkDir("/proc/self/fd", relative = true):
    inc n
  max(0, n - 1)

proc bytes(s: string): seq[byte] =
  result = newSeqOfCap[byte](s.len)
  for c in s:
    result.add(byte(c))

proc runReaderOpenArm(baseDir, label: string, maxSegBytes: int64, objectsCount, opens: int): JsonNode =
  let dir = baseDir / ("arm_" & label.replace(" ", "_"))
  removeDir(dir)
  createDir(dir)
  defer: removeDir(dir)

  let fdsBeforeWriter = countOpenFds()
  var ds = openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = maxSegBytes,
                               syncEveryCommit = false)
  let fsCheck = verifyExt4Filesystem(dir)

  for i in 0 ..< objectsCount:
    let res = ds.postGitObject256(gokBlob, bytes("ridx object " & align($i, 8, '0') & "\n"))
    doAssert res.ok, res.err
    if i mod 500 == 499:
      ds.syncOrdered()

  ds.syncOrdered()
  discard ds.rollPackSegment()
  ds.syncOrdered()

  let view = ds.sealedIndexView()
  doAssert view.overlay.len == 0, &"expected overlay=0, got {view.overlay.len}"
  var totalSegs = 0
  for _, seg in ds.segments:
    if not seg.unlinked:
      inc totalSegs
  let sealedSegs = view.sealed.len

  let fdsWriter = countOpenFds()
  let writerFdDelta = fdsWriter - fdsBeforeWriter

  # Single reader FD delta + post-close leak
  let r1 = openSnapshotReader(ds)
  let singleReaderFdDelta = countOpenFds() - fdsWriter
  r1.close()
  let leakAfterSingle = countOpenFds() - fdsWriter
  doAssert leakAfterSingle == 0, &"FD leak after 1 reader: {leakAfterSingle}"

  # Peak +8 concurrent readers FD delta + post-close leak
  var readers = newSeq[RoCaosSnapshotReader](8)
  for k in 0 ..< 8:
    readers[k] = openSnapshotReader(ds)
  let eightReadersFdDelta = countOpenFds() - fdsWriter
  for k in 0 ..< 8:
    readers[k].close()
  let leakAfterEight = countOpenFds() - fdsWriter
  doAssert leakAfterEight == 0, &"FD leak after 8 readers: {leakAfterEight}"

  # Warmup + 300 timed `openSnapshotReader` opens
  for _ in 0 ..< 10:
    let rw = openSnapshotReader(ds)
    rw.close()

  var latUs = newSeqOfCap[float](opens)
  for _ in 0 ..< opens:
    let t0 = getMonoTime()
    let r = openSnapshotReader(ds)
    let dt = micros(t0)
    latUs.add(dt)
    r.close()

  let leakAfterBench = countOpenFds() - fdsWriter
  doAssert leakAfterBench == 0, &"FD leak after {opens} opens: {leakAfterBench}"
  ds.close()

  let p50 = pct(latUs, 0.50)
  let p95 = pct(latUs, 0.95)
  let p99 = pct(latUs, 0.99)
  echo &"{label:<16} | segs {totalSegs:>3}/{sealedSegs:<3} | writer +{writerFdDelta:<3} | +1 rdr +{singleReaderFdDelta:<3} (+8 rdrs +{eightReadersFdDelta:<4}, leak={leakAfterEight}) | p50/p95/p99 = {p50:>6.2f} / {p95:>6.2f} / {p99:>6.2f} us (ext4={fsCheck.isExt4})"

  %*{
    "arm": label,
    "max_segment_bytes": maxSegBytes,
    "objects": objectsCount,
    "overlay_objects": view.overlay.len,
    "total_segments": totalSegs,
    "sealed_segments": sealedSegs,
    "is_ext4": fsCheck.isExt4,
    "fs_magic_hex": fsCheck.fsMagicHex,
    "writer_fd_delta": writerFdDelta,
    "single_reader_fd_delta": singleReaderFdDelta,
    "eight_readers_fd_delta": eightReadersFdDelta,
    "post_close_fd_leak": leakAfterEight,
    "opens": opens,
    "reader_open_us": {
      "p50": p50,
      "p95": p95,
      "p99": p99
    }
  }

type
  DoctorMode = enum
    dmNone, dmLockFreeDir, dmSharedSnapshot

  DoctorWorkerArg = object
    mode: DoctorMode
    dir: string
    ds: RoCaosDiskStore
    storeLock: ptr Lock
    stopFlag: ptr int
    runsDone: ptr int
    healthyRuns: ptr int

proc doctorLoop(arg: DoctorWorkerArg) {.thread.} =
  {.cast(gcsafe).}:
    while atomicLoadN(arg.stopFlag, ATOMIC_RELAXED) == 0:
      var r: RoCaosSnapshotReader
      if arg.mode == dmLockFreeDir:
        r = openLockFreeReader(arg.dir)
      else:
        acquire(arg.storeLock[])
        try:
          r = openSnapshotReader(arg.ds)
        finally:
          release(arg.storeLock[])
      let rep = r.doctor(fullScrub = true)
      r.close()
      atomicInc(arg.runsDone[])
      if rep.healthy:
        atomicInc(arg.healthyRuns[])

proc runWriterStallArm(baseDir, label: string, mode: DoctorMode,
                       preloadObjects, batches: int): JsonNode =
  let dir = baseDir / ("stall_" & $mode)
  removeDir(dir)
  createDir(dir)
  defer: removeDir(dir)

  var ds = openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 1024 * 1024,
                               syncEveryCommit = true)
  var lastOid: Digest256
  doAssert ds.beginWriteBatch()
  for i in 0 ..< preloadObjects:
    let p = ds.postGitObject256(gokBlob, bytes("preload blob " & $i & " " & repeat("x", 96) & "\n"))
    doAssert p.ok, p.err
    lastOid = p.oid256
  doAssert ds.batchCasRef256("refs/heads/preload", lastOid).status == wbsOk
  let c0 = ds.commitWriteBatch()
  doAssert c0.status == wbsOk, c0.err
  ds.writeIndexSnapshot()

  var storeLock: Lock
  initLock(storeLock)
  defer: deinitLock(storeLock)

  var stopFlag = 0
  var runsDone = 0
  var healthyRuns = 0
  var worker: Thread[DoctorWorkerArg]
  if mode != dmNone:
    createThread(worker, doctorLoop, DoctorWorkerArg(
      mode: mode, dir: dir, ds: ds, storeLock: addr storeLock,
      stopFlag: addr stopFlag, runsDone: addr runsDone, healthyRuns: addr healthyRuns))
    while atomicLoadN(addr runsDone, ATOMIC_RELAXED) == 0:
      sleep(1)

  var commitUs = newSeqOfCap[float](batches)
  var lockWaitUs = newSeqOfCap[float](batches)
  for b in 0 ..< batches:
    let tWait0 = getMonoTime()
    acquire(storeLock)
    let waitDt = micros(tWait0)
    let t0 = getMonoTime()
    try:
      doAssert ds.beginWriteBatch()
      var tip: Digest256
      for j in 0 ..< 4:
        let p = ds.postGitObject256(gokBlob,
          bytes(&"live batch {b} item {j} " & repeat("y", 128) & "\n"))
        doAssert p.ok, p.err
        tip = p.oid256
      doAssert ds.batchCasRef256("refs/heads/live_a", tip).status == wbsOk
      doAssert ds.batchCasRef256("refs/heads/live_b", tip).status == wbsOk
      let cm = ds.commitWriteBatch()
      doAssert cm.status == wbsOk, cm.err
    finally:
      release(storeLock)
    commitUs.add(micros(t0))
    lockWaitUs.add(waitDt)

  if mode != dmNone:
    atomicStoreN(addr stopFlag, 1, ATOMIC_RELAXED)
    joinThread(worker)

  ds.close()
  let p50 = pct(commitUs, 0.50)
  let p95 = pct(commitUs, 0.95)
  let p99 = pct(commitUs, 0.99)
  let w99 = pct(lockWaitUs, 0.99)
  echo &"{label:<36} | commits={batches} | doctor_runs={runsDone:>3} (healthy={healthyRuns:>3}) | commit p50/p95/p99 = {p50:>7.1f} / {p95:>7.1f} / {p99:>7.1f} us (lock_wait p99 = {w99:>5.1f} us)"

  %*{
    "arm": label,
    "mode": $mode,
    "preload_objects": preloadObjects,
    "batches": batches,
    "concurrent_doctor_runs": runsDone,
    "concurrent_doctor_healthy": healthyRuns,
    "batch_commit_us": {
      "p50": p50,
      "p95": p95,
      "p99": p99
    },
    "store_lock_wait_us": {
      "p50": pct(lockWaitUs, 0.50),
      "p95": pct(lockWaitUs, 0.95),
      "p99": w99
    }
  }

proc main() =
  raiseSoftNofile(16384)
  var outPath = ""
  var workDir = getCurrentDir() / ".rocaos_ext4_bench_tmp_" & $getCurrentProcessId()
  var objectsCount = 100_000
  var opens = 300
  var i = 1
  while i <= paramCount():
    case paramStr(i)
    of "--out":
      inc i
      outPath = paramStr(i)
    of "--work-dir":
      inc i
      workDir = paramStr(i)
    of "--objects":
      inc i
      objectsCount = parseInt(paramStr(i))
    of "--opens":
      inc i
      opens = parseInt(paramStr(i))
    else:
      quit("unknown arg: " & paramStr(i), 2)
    inc i

  createDir(workDir)
  defer: removeDir(workDir)

  echo "=== 1. 100k Cold-Tiered Objects: openSnapshotReader Latency & /proc/self/fd Counts ==="
  var readerArms = newJArray()
  for (label, segBytes) in [("16 MiB slabs", 16'i64 * 1024 * 1024),
                            ("1 MiB slabs", 1'i64 * 1024 * 1024),
                            ("64 KiB slabs", 64'i64 * 1024)]:
    readerArms.add(runReaderOpenArm(workDir, label, segBytes, objectsCount, opens))

  echo "\n=== 2. Active Writer Durable WriteBatch Commit Latency Beside Full-Scrub Reader::doctor ==="
  var stallArms = newJArray()
  stallArms.add(runWriterStallArm(workDir, "writer_alone", dmNone, 20_000, 150))
  stallArms.add(runWriterStallArm(workDir, "beside_open_dir_doctor_scrub", dmLockFreeDir, 20_000, 150))
  stallArms.add(runWriterStallArm(workDir, "beside_shared_reader_doctor_scrub", dmSharedSnapshot, 20_000, 150))

  let report = %*{
    "benchmark": "rocaos_ext4_reader_and_doctor_wave8",
    "reader_open_100k": readerArms,
    "writer_commit_beside_doctor": stallArms
  }
  if outPath.len > 0:
    createDir(parentDir(outPath))
    writeFile(outPath, report.pretty() & "\n")
    echo "\nWrote JSON report to " & outPath

when isMainModule:
  main()

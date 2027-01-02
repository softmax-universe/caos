## 4-way CAOS replay + `index.snap` scaling benchmark (caos#686 review item 4a).
##
##   bench_caos_replay [--smoke | --full] [--work-dir DIR] [--out FILE] [--allow-non-ext4]
##
## Arms: (a) loose objects, (b) Layer-1 slabs + zlib/delta, (c) (b) + ring accumulators,
## (d) 64-byte rotary cell stream with Git export at sealed boundaries.
## Refuses to measure off `ext4` unless `--allow-non-ext4`, and always records the real magic.

import std/[json, monotimes, os, strutils]
import ./[bench_caos_trace, bench_caos_arms, bench_caos_scale, bench_caos_real_git]

type
  LinuxStatfs {.importc: "struct statfs", header: "<sys/statfs.h>", pure, incompleteStruct.} = object
    f_type: clong

proc cStatfs(path: cstring, buf: var LinuxStatfs): cint {.importc: "statfs", header: "<sys/statfs.h>".}

proc statfsMagic(path: string): string =
  var sfs: LinuxStatfs
  if cStatfs(path.cstring, sfs) != 0:
    raiseOSError(osLastError(), "statfs failed on " & path)
  var hex = toHex(int64(uint64(sfs.f_type) and 0xFFFFFFFF'u64), 8).toLowerAscii()
  hex = hex.strip(trailing = false, chars = {'0'})
  "0x" & hex

func fsName(magic: string): string =
  case magic
  of "0xef53": "ext4" # shared by ext2/3/4
  of "0x794c7630": "overlayfs"
  of "0x1021994": "tmpfs"
  else: "other"

proc main() =
  var full = false
  var allowNonExt4 = false
  var realGitOnly = false
  var workDir = getTempDir() / ("rocaos_replay_" & $getCurrentProcessId())
  var outPath = ""
  var realGitRepo = ""
  var realGitLabel = "softmax-universe/caos"
  var realGitTip = DefaultCaosTip
  var realGitOutPath = ""
  var caosdArchiveRepo = ""
  var caosdArchiveTree = DefaultCaosdArchiveTree
  var caosdOutPath = ""
  var caosdOnly = false
  var i = 1
  while i <= paramCount():
    case paramStr(i)
    of "--smoke": full = false
    of "--full": full = true
    of "--allow-non-ext4": allowNonExt4 = true
    of "--work-dir":
      inc i
      workDir = paramStr(i)
    of "--out":
      inc i
      outPath = paramStr(i)
    of "--real-git-repo":
      inc i
      realGitRepo = paramStr(i)
    of "--real-git-label":
      inc i
      realGitLabel = paramStr(i)
    of "--real-git-tip":
      inc i
      realGitTip = paramStr(i)
    of "--real-git-out":
      inc i
      realGitOutPath = paramStr(i)
    of "--real-git-only":
      realGitOnly = true
    of "--caosd-archive-repo":
      inc i
      caosdArchiveRepo = paramStr(i)
    of "--caosd-archive-tree":
      inc i
      caosdArchiveTree = paramStr(i)
    of "--caosd-out":
      inc i
      caosdOutPath = paramStr(i)
    of "--caosd-only":
      caosdOnly = true
    else:
      quit("unknown argument: " & paramStr(i), 2)
    inc i
  if outPath.len == 0:
    outPath =
      if full: currentSourcePath().parentDir().parentDir() / "results" / "rocaos_4way_replay_benchmark.json"
      else: workDir & ".smoke.json"

  # Only this subdirectory is ever removed, never the directory the caller named.
  let scratch = workDir / "rocaos_replay_scratch"
  removeDir(scratch)
  createDir(scratch)
  let magic = statfsMagic(scratch)
  if magic != "0xef53" and not allowNonExt4:
    removeDir(scratch)
    quit("work dir is on " & fsName(magic) & " (statfs " & magic &
         "), not ext4; pass --allow-non-ext4 for a functional run", 3)

  let t0 = getMonoTime()
  if caosdOnly:
    doAssert caosdArchiveRepo.len > 0, "--caosd-only requires --caosd-archive-repo"
    let cOut =
      if caosdOutPath.len > 0: caosdOutPath
      else: currentSourcePath().parentDir().parentDir() / "results" / "rocaos_real_caosd_objects_replay.json"
    var cReport = runCapturedCaosdStoreReplay(
      scratch, caosdArchiveRepo, caosdArchiveTree,
      readSamples = (if full: 5_000 else: 200)
    )
    cReport["mode"] = %(if full: "full" else: "smoke")
    cReport["filesystem"] = %*{"name": fsName(magic), "statfs_f_type": magic}
    cReport["total_runtime_s"] = %(msSince(t0) / 1000.0)
    removeDir(scratch)
    createDir(parentDir(absolutePath(cOut)))
    writeFile(cOut, cReport.pretty() & "\n")
    echo cReport.pretty()
    return

  if realGitOnly:
    doAssert realGitRepo.len > 0, "--real-git-only requires --real-git-repo"
    let rgOut =
      if realGitOutPath.len > 0: realGitOutPath
      else: currentSourcePath().parentDir().parentDir() / "results" / "rocaos_real_caos_git_replay.json"
    var rgReport = runRealGitReplay(
      scratch, realGitRepo, realGitLabel, realGitTip,
      readSamples = (if full: 5_000 else: 200)
    )
    rgReport["mode"] = %(if full: "full" else: "smoke")
    rgReport["filesystem"] = %*{"name": fsName(magic), "statfs_f_type": magic}
    rgReport["total_runtime_s"] = %(msSince(t0) / 1000.0)
    removeDir(scratch)
    createDir(parentDir(absolutePath(rgOut)))
    writeFile(rgOut, rgReport.pretty() & "\n")
    echo rgReport.pretty()
    return

  let nSteps = if full: 120 else: 24
  let sizes = if full: @[5_000, 20_000, 50_000] else: @[200, 500, 1_000]
  let (trace, links) = generateTrace(nSteps)
  let reads = headObjects(trace)
  let cfg = ArmConfig(workDir: scratch,
                      unbatchedSteps: (if full: 20 else: 3),
                      readSamples: (if full: 5_000 else: 0))

  let arms = %*{
    "a_loose_objects": runLooseArm(cfg, trace, reads),
    "b_layer1_slabs": runSlabArm(cfg, trace, reads, rings = false),
    "c_layer1_slabs_plus_rings": runSlabArm(cfg, trace, reads, rings = true),
    "d_rotary_stream_boundary_git": runStreamArm(cfg, trace, links, reads)}
  let scaling = runScale(scratch, sizes)

  if realGitRepo.len > 0:
    let rgOut =
      if realGitOutPath.len > 0: realGitOutPath
      else: currentSourcePath().parentDir().parentDir() / "results" / "rocaos_real_caos_git_replay.json"
    let rg0 = getMonoTime()
    var rgReport = runRealGitReplay(
      scratch, realGitRepo, realGitLabel, realGitTip,
      readSamples = (if full: 5_000 else: 200)
    )
    rgReport["mode"] = %(if full: "full" else: "smoke")
    rgReport["filesystem"] = %*{"name": fsName(magic), "statfs_f_type": magic}
    rgReport["total_runtime_s"] = %(msSince(rg0) / 1000.0)
    createDir(parentDir(absolutePath(rgOut)))
    writeFile(rgOut, rgReport.pretty() & "\n")

  let report = %*{
    "mode": (if full: "full" else: "smoke"),
    "filesystem": {"name": fsName(magic), "statfs_f_type": magic},
    "trace": traceShape(trace),
    "arms": arms,
    "index_snap_scaling": scaling,
    "notes": [
      "fsyncs counts file fsyncs, plus directory fsyncs for loose objects only; RoCAOS directory fsyncs at segment creation and unlink are not counted.",
      "write_batched syncs once per trace step; write_unbatched syncs every object (arm d: every file write) over the first steps only.",
      "get samples 5,000 deterministic random warm-cache reads over HEAD-reachable blobs/trees (get_historical on arms a-c samples 5,000 reads over non-HEAD historical commits, trees, and superseded blobs prior to GC).",
      "Arm d keeps no intermediate trees or commits, and its stream log has no WAL or torn-tail repair, so its bytes and fsyncs are not like for like with arms a to c."],
    "total_runtime_s": msSince(t0) / 1000.0}

  removeDir(scratch)
  createDir(parentDir(absolutePath(outPath)))
  writeFile(outPath, report.pretty() & "\n")
  echo report.pretty()

when isMainModule:
  main()

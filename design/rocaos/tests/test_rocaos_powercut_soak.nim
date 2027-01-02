## Wave 4.2: deterministic multi-seed soak of the whole engine with power cuts, single-bit
## flips, hot backups and a concurrent snapshot reader (`docs/POWERCUT_SOAK_VERIFICATION.md`).
## Build with `--threads:on --mm:atomicArc -d:useMalloc`. Never more than two threads.
##
## Knobs: `ROCAOS_SOAK_STEPS` (steps per seed), `ROCAOS_SOAK_SEEDS` (number of seeds),
## `ROCAOS_SOAK_SEED` (run that one seed only), `ROCAOS_LIB_PATH` (`librocaos.so`, to also check
## the C ABI's `ROCAOS_ERR_CORRUPTION`).

import std/[algorithm, dynlib, monotimes, os, random, sets, strutils, tables, times]
import ../src/[rocaos_crypto, rocaos_cell, rocaos_store, rocaos_disk, rocaos_reader]

const
  DefaultSteps = 160
  DefaultSeeds = 4
  CheckpointEvery = 40
  SegmentBytes = 4096'i64
  WalBytes = 4096'i64
  Handles = ["h0", "h1"]

type
  Model = object
    ## What was written; a successful read may never differ from it.
    content: Table[Digest256, tuple[kind: GitObjectKind, body: seq[byte]]]
    handles: Table[tuple[handle, path: string], Digest256]
    tips: array[2, array[2, Digest256]] ## [sha1][branch]
    gitlink: array[2, Digest256]

  Stats = object
    ops, powerCuts, flips, refused, lazy, rebuilt, unnamed, deltas, sealed, backups, readerReads, merges, iblt: int
    flipKinds: Table[string, int]

  Soak = object
    seed: int
    step: int
    rng: Rand
    root, dir: string
    ds: RoCaosDiskStore
    horizon: int
    m: Model

var stats: Stats

proc fail(s: Soak, what: string) {.noreturn.} =
  raise newException(AssertionDefect,
    "seed " & $s.seed & " step " & $s.step & ": " & what &
    "  (replay: ROCAOS_SOAK_SEED=" & $s.seed & ")")

template check(s: Soak, cond: bool, what: string) =
  if not cond: s.fail(what)

proc bytes(x: string): seq[byte] =
  for c in x: result.add(byte(c))

proc openStore(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = SegmentBytes,
                      syncEveryCommit = false, maxWalSegmentBytes = WalBytes)

# ---------------------------------------------------------------------------
# Writes
# ---------------------------------------------------------------------------

proc post(s: var Soak, kind: GitObjectKind, body: seq[byte], sha1: bool): Digest256 =
  if sha1:
    let r = s.ds.postGitObject160(kind, body)
    s.check(r.ok, "post sha1: " & r.err)
    result = widenOid160(r.oid160)
  else:
    let r = s.ds.postGitObject256(kind, body)
    s.check(r.ok, "post sha256: " & r.err)
    result = r.oid256
  s.m.content[result] = (kind, body)

proc payload(s: var Soak): seq[byte] =
  ## Shared compressible prefix with a few edits (zlib and delta chains), or noise.
  case s.rng.rand(3)
  of 0:
    result = newSeq[byte](1 + s.rng.rand(1500))
    for b in result.mitems: b = byte(s.rng.rand(255))
  of 1:
    result = bytes("tiny " & $s.rng.rand(40))
  else:
    for i in 0 ..< 30: result.add(bytes("line " & $i & " " & $(i * 7919 + s.seed) & "\n"))
    for _ in 0 .. s.rng.rand(2):
      result[s.rng.rand(result.high)] = byte(ord('a') + s.rng.rand(25))

proc tree(s: var Soak, entries: openArray[(string, string, Digest256)], sha1: bool): Digest256 =
  var sorted = @entries
  sorted.sort(proc(a, b: (string, string, Digest256)): int =
    gitTreeEntryCmp(a[0], a[1], b[0], b[1]))
  var es: seq[GitTreeEntry]
  for (mode, name, oid) in sorted:
    es.add(GitTreeEntry(mode: mode, name: name, childOid: oid))
  s.post(gokTree, serializeTreeRecipe(es, sha1), sha1)

proc commitObject(s: var Soak, root, parent: Digest256, msg: string, sha1: bool): Digest256 =
  var text = "tree " & oidHex(root) & "\n"
  if parent != default(Digest256): text.add("parent " & oidHex(parent) & "\n")
  text.add("author a <a> 0 +0000\ncommitter a <a> 0 +0000\n\n" & msg & "\n")
  s.post(gokCommit, bytes(text), sha1)

proc branchRef(b: int): string = "refs/heads/b" & $b

proc pin(s: var Soak, name: string, oid: Digest256, sha1: bool) =
  let ok =
    if sha1: s.ds.pinGitRef160(name, narrowOid160(oid))
    else: s.ds.pinGitRef256(name, oid)
  s.check(ok, "cannot pin " & name)

proc commitStep(s: var Soak) =
  let sha1 = s.rng.rand(1) == 0
  let ns = ord(sha1)
  let b = s.rng.rand(1)
  # The submodule commit is reachable only through `160000` entries (and is posted again if it
  # was collected while no kept tree named it).
  let empty = s.tree([], sha1)
  s.m.gitlink[ns] = s.commitObject(empty, default(Digest256), "submodule " & $s.seed, sha1)
  let blobA = s.post(gokBlob, s.payload(), sha1)
  let blobB = s.post(gokBlob, s.payload(), sha1)
  let sub = s.tree([("100644", "b", blobB)], sha1)
  let root = s.tree([("100644", "a", blobA), ("40000", "d", sub),
                     ("160000", "vendor", s.m.gitlink[ns])], sha1)
  s.m.tips[ns][b] = s.commitObject(root, s.m.tips[ns][b], "step " & $s.step, sha1)
  s.pin(branchRef(b), s.m.tips[ns][b], sha1)

proc wsName(sha1: bool, i: int): string = (if sha1: "s" else: "w") & $i

proc live(s: var Soak, oid: Digest256): bool =
  if isSha1Key(oid): s.ds.headGitObject160(narrowOid160(oid), countTouch = false)
  else: s.ds.headGitObject256(oid, countTouch = false)

proc someBlob(s: var Soak, sha1: bool): Digest256 =
  s.post(gokBlob, bytes("leaf " & $s.rng.rand(60) & " " & $s.seed), sha1)

proc workspaceStep(s: var Soak) =
  let sha1 = s.rng.rand(2) == 0
  let parent = wsName(sha1, 0)
  let child = wsName(sha1, 1)
  let other = wsName(sha1, 2)
  for id in [parent, child, other]:
    s.check(s.ds.createWorkspace(id, sha1).status == wosOk, "create workspace")
  case s.rng.rand(9)
  of 0, 1, 2:
    let ws = [parent, child, other][s.rng.rand(2)]
    let path = "f/" & $s.rng.rand(12)
    let st = s.ds.putWorkspaceLeaf(ws, path, "100644", s.someBlob(sha1))
    s.check(st.status in {wosOk, wosInvalidArg}, "put leaf: " & st.err)
  of 3:
    discard s.ds.deleteWorkspaceLeaf([parent, child][s.rng.rand(1)], "f/" & $s.rng.rand(12))
  of 4:
    discard s.ds.mountWorkspaceSubhandle(parent, "m" & $s.rng.rand(2), child)
  of 5:
    if s.rng.rand(1) == 0: discard s.ds.unmountWorkspaceSubhandle(parent, "m" & $s.rng.rand(2))
    else: discard s.ds.moveWorkspaceMount(parent, "m" & $s.rng.rand(2), "m" & $s.rng.rand(2))
  of 6:
    let base = wsName(sha1, 3)
    s.check(s.ds.createWorkspace(base, sha1).status == wosOk, "create workspace")
    let r = s.ds.mergeWorkspaces3Way(base, child, other, wsName(sha1, 4))
    if r.status == wosOk: inc stats.merges
  of 7:
    # Round trip through the cached 128-bucket prefix: `replica` becomes `parent`.
    let replica = wsName(sha1, 5)
    s.check(s.ds.createWorkspace(replica, sha1).status == wosOk, "create workspace")
    var wire: seq[byte]
    var err: string
    s.check(s.ds.encodeWorkspaceRatelessIblt(parent, 128, wire, err) == wosOk, "encode: " & err)
    let r = s.ds.reconcileWorkspaceRatelessIblt(replica, wire, true)
    if r.status == wosOk:
      s.check(s.ds.getWorkspaceStepId(replica) == s.ds.getWorkspaceStepId(parent),
              "IBLT round trip did not converge")
      inc stats.iblt
  else:
    let r = s.ds.checkpointWorkspaceTree(parent)
    if r.ok:
      s.check(s.live(r.root), "spliced checkpoint root is not live")

proc handleStep(s: var Soak) =
  let h = Handles[s.rng.rand(Handles.high)]
  let path = "p" & $s.rng.rand(5)
  if s.rng.rand(5) == 0:
    if s.ds.deleteHandleEntry(h, path): s.m.handles.del((h, path))
  else:
    var body = s.payload()
    if s.rng.rand(1) == 0: body.setLen(min(body.len, 1 + s.rng.rand(300))) # cell-sized
    let leaf = uint8(1 + parseInt(path[1 .. ^1]))
    let r = s.ds.putBulkOrGitDelta(h, path, body, [70'u8, 1, 1, 1, leaf], default(OverlayIPv6),
                                   hlcTick = uint64(s.step + 1))
    s.check(r.ok, "handle put")
    let oid = gitObjectKey("blob", body, false).digest
    s.m.content[oid] = (gokBlob, body)
    s.m.handles[(h, path)] = oid

proc gcStep(s: var Soak) =
  s.ds.advanceEpoch()
  discard s.ds.sweepGcStage1Tombstone()
  if s.rng.rand(1) == 0:
    s.ds.advanceEpoch()
    s.ds.advanceEpoch()
    discard s.ds.sweepGcStage2Reclaim()
  if s.rng.rand(2) == 0:
    discard s.ds.compactSparseSegments(0.3 + s.rng.rand(0.65))

# ---------------------------------------------------------------------------
# Observation
# ---------------------------------------------------------------------------

type Read = tuple[found: bool, body: seq[byte]]

proc read(ds: RoCaosDiskStore, oid: Digest256): Read =
  let got =
    if isSha1Key(oid): ds.getGitObject160(narrowOid160(oid), allowTombstoned = true,
                                          countTouch = false)
    else: ds.getGitObject256(oid, allowTombstoned = true, countTouch = false)
  (got.ok, got.content)

proc fingerprint(ds: RoCaosDiskStore): string =
  ## Everything a caller can observe that recovery has to preserve.
  var lines: seq[string]
  for oid in ds.store.gitObjects256.keys:
    let g = ds.store.gitObjects256.peek(oid) # no slab read: a damaged tree is judged by `read`
    if g.lifecycle != olcReclaimed:
      lines.add("o " & oidHex(oid) & " " & $g.kind & " " & $g.lifecycle)
  for name, oid in ds.store.gitRefs256:
    lines.add("r " & name & " " & oidHex(oid))
  for hid, h in ds.store.handles:
    for path, e in h.entries:
      lines.add("h " & hid & " " & path & " " & (if e.hasGitBlob: oidHex(e.gitBlobOid) else: "-"))
  var ids: seq[string]
  for id in ds.store.workspaces.keys: ids.add(id)
  for id in ids:
    var wire: seq[byte]
    var err: string
    doAssert ds.encodeWorkspaceRatelessIblt(id, 128, wire, err) == wosOk, err
    lines.add("w " & id & " " & digestToHex(ds.getWorkspaceStepId(id)) & " " &
              digestToHex(sha256Digest(wire)))
  lines.add("e " & $ds.store.currentEpoch & " horizon " & $ds.store.commitHorizonDepth)
  lines.sort()
  lines.join("\n")

proc diff(a, b: string): string =
  let x = a.splitLines.toHashSet
  let y = b.splitLines.toHashSet
  "lost " & $(x - y) & " gained " & $(y - x)

proc hexField(line, name: string): seq[Digest256] =
  ## Ids of the `tree`/`parent` headers of a commit body.
  for l in line.splitLines:
    if l.len == 0: break
    if l.startsWith(name & " "):
      let hex = l[name.len + 1 .. ^1]
      var d: Digest256
      var d1: Digest160
      if hex.len == 40 and parseHexDigest160(hex, d1): result.add(widenOid160(d1))
      elif parseHexDigest256(hex, d): result.add(d)

proc expectRead(s: var Soak, oid: Digest256, why: string) =
  let got = s.ds.read(oid)
  s.check(got.found, why & ": lost " & oidHex(oid))
  s.check(got.body == s.m.content[oid].body, why & ": wrong bytes for " & oidHex(oid))

proc checkTree(s: var Soak, oid: Digest256) =
  s.expectRead(oid, "tree")
  for e in s.ds.store.gitObjects256[oid].treeEntries:
    if e.mode == "40000": s.checkTree(e.childOid)
    elif e.mode == "160000": s.expectRead(e.childOid, "gitlink")
    else: s.expectRead(e.childOid, "blob")

proc checkRoots(s: var Soak) =
  ## Everything reachable within the horizon is there, byte for byte.
  for sha1 in [false, true]:
    for b in 0 .. 1:
      var at = s.m.tips[ord(sha1)][b]
      var depth = 0
      while at != default(Digest256) and depth <= s.horizon:
        s.expectRead(at, "commit at depth " & $depth)
        let text = cast[string](s.m.content[at].body)
        for root in hexField(text, "tree"): s.checkTree(root)
        let parents = hexField(text, "parent")
        at = if parents.len > 0: parents[0] else: default(Digest256)
        inc depth
  for key, oid in s.m.handles:
    s.expectRead(oid, "handle " & key.handle & "/" & key.path)
  var leaves: seq[Digest256]
  for id, ws in s.ds.store.workspaces:
    for path, e in ws.state.leaves: leaves.add(e.oid)
  for oid in leaves: s.expectRead(oid, "workspace leaf")
  # No successful read ever differs from what was written.
  for oid, want in s.m.content:
    let got = s.ds.read(oid)
    s.check(not got.found or got.body == want.body, "wrong bytes for " & oidHex(oid))

proc dirImage(dir: string): OrderedTable[string, string] =
  for kind, path in walkDir(dir):
    let name = extractFilename(path)
    if kind == pcFile and name != "rocaos.lock": result[name] = readFile(path)
  result.sort(proc(a, b: (string, string)): int = cmp(a[0], b[0]))

proc cloneImage(src, dst: string) =
  removeDir(dst)
  createDir(dst)
  for kind, path in walkDir(src):
    if kind == pcFile: copyFile(path, dst / extractFilename(path))

# ---------------------------------------------------------------------------
# Concurrent snapshot reader (the only other thread)
# ---------------------------------------------------------------------------

type ReadJob = object
  r: RoCaosSnapshotReader
  oids: seq[Digest256]
  bodies: seq[seq[byte]]
  reads, failures: int
  scrubFindings: string

proc readLoop(job: ptr ReadJob) {.thread.} =
  {.cast(gcsafe).}:
    for round in 0 ..< 3:
      for i, oid in job.oids:
        var kind: GitObjectKind
        var raw: seq[byte]
        let got = job.r.readObject(oid, kind, raw)
        let body = job.bodies[i]
        if not (got.live and got.ok and raw.len > body.len and
                raw[raw.len - body.len .. ^1] == body):
          inc job.failures
        inc job.reads
      if round == 1:
        let rep = job.r.scrub()
        if not rep.ok: job.scrubFindings = $rep.findings

type ReaderRun = object
  thread: Thread[ptr ReadJob]
  job: ReadJob
  running: bool

proc join(s: var Soak, run: var ReaderRun) =
  if not run.running: return
  joinThread(run.thread)
  run.running = false
  stats.readerReads += run.job.reads
  s.check(run.job.failures == 0, $run.job.failures & " concurrent reads failed")
  s.check(run.job.scrubFindings.len == 0, "reader scrub next to writer: " & run.job.scrubFindings)
  run.job.r.close()

proc start(s: var Soak, run: var ReaderRun) =
  run.job = ReadJob(r: s.ds.openSnapshotReader())
  for oid, want in s.m.content:
    if s.live(oid):
      run.job.oids.add(oid)
      run.job.bodies.add(want.body)
  run.running = true
  createThread(run.thread, readLoop, addr run.job)

# ---------------------------------------------------------------------------
# File layouts, parsed here independently of the engine
# ---------------------------------------------------------------------------

type Span = tuple[at, len: int]

proc be32(data: string, at: int): int =
  for i in 0 ..< 4: result = (result shl 8) or ord(data[at + i])

proc walFrames(data: string): seq[Span] =
  var at = 0
  while at + 8 <= data.len and data[at ..< at + 4] == "RWL1":
    let len = 8 + be32(data, at + 4) + 16
    if at + len > data.len: break
    result.add((at, len))
    at += len

proc slabRecords(data: string): seq[Span] =
  var at = 0
  while at + PackMinRecordBytes <= data.len and data[at ..< at + 4] == "RPK1":
    let len = PackMinRecordBytes + be32(data, at + 9)
    if at + len > data.len: break
    result.add((at, len))
    at += len

proc walSeqs(dir: string): seq[uint32] =
  for kind, path in walkDir(dir):
    var id: uint32
    if parseWalSegmentIdFromFileName(extractFilename(path), id): result.add(id)
  result.sort()

proc slabIds(dir: string): seq[uint32] =
  for kind, path in walkDir(dir):
    var id: uint32
    if parsePackSegmentIdFromFileName(extractFilename(path), id): result.add(id)
  result.sort()


# ---------------------------------------------------------------------------
# Power cuts
# ---------------------------------------------------------------------------

proc fileSizes(dir: string): Table[string, int] =
  for kind, path in walkDir(dir):
    if kind == pcFile: result[extractFilename(path)] = int(getFileSize(path))

proc tear(s: var Soak, want: string, sizes: Table[string, int], what: string) =
  let full = s.root / "full"
  let cut = s.root / "cut"
  cloneImage(s.dir, full)
  let wals = walSeqs(full)
  let slabs = slabIds(full)
  for round in 0 ..< 3:
    cloneImage(full, cut)
    let walName = walSegmentFileName(wals[^1])
    let data = readFile(cut / walName)
    let frames = walFrames(data)
    s.check(frames.len > 0, "no WAL frame in " & walName)
    let last = frames[^1]
    writeFile(cut / walName, data[0 ..< last.at + s.rng.rand(last.len - 1)])
    var torn = @[CellsSlabFileName]
    if slabs.len > 0: torn.add(packSegmentFileName(slabs[^1]))
    for name in torn:
      let now = int(getFileSize(cut / name))
      let lo = min(now, sizes.getOrDefault(name, 0))
      writeFile(cut / name, readFile(cut / name)[0 ..< lo + s.rng.rand(now - lo)])
    # Temporary files of a checkpoint and of a segment seal that never got renamed.
    if fileExists(cut / "index.snap"):
      let snap = readFile(cut / "index.snap")
      writeFile(cut / "index.snap.tmp.999.1", snap[0 ..< s.rng.rand(snap.len - 1)])
    writeFile(cut / ("pack_delta_" & align($(slabs.len + 1), 6, '0') & RidxTmpSuffix), "RRX1\0\0")

    var ds: RoCaosDiskStore
    try:
      ds = openStore(cut)
    except CatchableError as e:
      s.fail("power cut during " & what & " not recovered: " & e.msg)
    # A rolled WAL file whose header was torn off leaves the earlier frames of the write,
    # which change nothing observable.
    let got = fingerprint(ds)
    s.check(got == want, "power cut during " & what & ": " & diff(want, got))
    ds.verifyFullDiskContents()
    let report = scrubDir(cut)
    s.check(report.ok, "scrub after power cut: " & $report.findings)
    # The recovered store takes writes and survives another reopen.
    let r = ds.postGitObject256(gokBlob, bytes("after the cut " & $s.step))
    s.check(r.ok, "write after recovery")
    ds.close()
    ds = openStore(cut)
    s.check(ds.getGitObject256(r.oid256).ok, "write after recovery lost")
    ds.close()
    inc stats.powerCuts
  removeDir(full)
  removeDir(cut)


proc powerCut(s: var Soak) =
  ## `M` is durable; one more write is in flight and only part of it reaches the disk:
  ## the newest slab and `cells.slab` end anywhere past `M`, the newest WAL file inside the
  ## write's commit frame. Recovery has to give exactly `M` back.
  s.ds.syncOrdered()
  let before = fingerprint(s.ds)
  var sizes = fileSizes(s.dir)

  let sha1 = s.rng.rand(1) == 0
  var inFlight = ""
  case s.rng.rand(3)
  of 0:
    var big = newSeq[byte](200 + s.rng.rand(5000))
    for b in big.mitems: b = byte(s.rng.rand(255))
    discard s.post(gokBlob, big, sha1)
    inFlight = "blob"
  of 1:
    let oid = s.someBlob(sha1)
    s.ds.syncOrdered()
    let path = "cut/" & $s.step
    let ws = wsName(sha1, 0)
    s.check(s.ds.createWorkspace(ws, sha1).status == wosOk, "create workspace")
    s.ds.syncOrdered()
    let mid = fingerprint(s.ds)
    sizes = fileSizes(s.dir)
    s.check(s.ds.putWorkspaceLeaf(ws, path, "100644", oid).status == wosOk, "put leaf")
    s.ds.syncOrdered()
    s.tear(mid, sizes, "workspace leaf")
    return
  of 2:
    let tip = s.m.tips[ord(sha1)][0]
    if tip == default(Digest256): return
    s.pin("refs/heads/cut" & $s.step, tip, sha1)
    inFlight = "ref"
  else:
    let h = Handles[0]
    let body = bytes("in flight " & $s.step & " " & repeat("x", s.rng.rand(400)))
    s.check(s.ds.putBulkOrGitDelta(h, "cut", body, [70'u8, 1, 1, 1, 9], default(OverlayIPv6),
                                   hlcTick = uint64(s.step + 1)).ok, "handle put")
    let oid = gitObjectKey("blob", body, false).digest
    s.m.content[oid] = (gokBlob, body)
    s.m.handles[(h, "cut")] = oid
    inFlight = "handle"
  s.ds.syncOrdered()
  s.tear(before, sizes, inFlight)

# ---------------------------------------------------------------------------
# Single-bit flips
# ---------------------------------------------------------------------------

type
  CScrubReport {.bycopy.} = object
    segmentsChecked, ridxChecked, recordsVerified, cellsVerified, findingCount: uint64
    findings: pointer

  CAbi = object
    loaded: bool
    scrubDir: proc(dir: cstring, rep: ptr CScrubReport): int32 {.cdecl.}
    reportFree: proc(rep: ptr CScrubReport) {.cdecl.}
    open: proc(dir: cstring, grace: int32, seg: int64, sync: int32,
               store: ptr pointer): int32 {.cdecl.}
    close: proc(store: pointer, snapshot: int32): int32 {.cdecl.}
    readerOpen: proc(store: pointer, reader: ptr pointer): int32 {.cdecl.}
    readerScrub: proc(reader: pointer, rep: ptr CScrubReport): int32 {.cdecl.}
    readerClose: proc(reader: pointer) {.cdecl.}

var cabi: CAbi

proc loadCAbi() =
  let path = getEnv("ROCAOS_LIB_PATH")
  if path.len == 0: return
  let lib = loadLib(path)
  doAssert lib != nil, "cannot load " & path
  template sym(field, name: untyped) =
    cabi.field = cast[typeof(cabi.field)](lib.symAddr(name))
    doAssert cabi.field != nil, name
  sym(scrubDir, "rocaos_scrub_dir")
  sym(reportFree, "rocaos_scrub_report_free")
  sym(open, "rocaos_open")
  sym(close, "rocaos_close")
  sym(readerOpen, "rocaos_reader_open")
  sym(readerScrub, "rocaos_reader_scrub")
  sym(readerClose, "rocaos_reader_close")
  cabi.loaded = true

const ErrCorruption = -6'i32

type Flip = object
  class, file: string
  at: int                 ## Byte in `file`
  bit: int
  kinds: set[ScrubFailure]
  segId: uint32
  lo, hi: uint64          ## Accepted finding offsets
  unprovable: bool        ## A cell that only an index can vouch for

proc flipBit(path: string, at, bit: int) =
  var data = readFile(path)
  data[at] = char(ord(data[at]) xor (1 shl bit))
  writeFile(path, data)

proc chooseFlips(s: var Soak, dir: string): seq[Flip] =
  let slabs = slabIds(dir)
  # Sealed slab: any bit of any record.
  if slabs.len > 1:
    let id = slabs[s.rng.rand(slabs.len - 2)]
    let name = packSegmentFileName(id)
    let records = slabRecords(readFile(dir / name))
    if records.len > 0:
      let r = records[s.rng.rand(records.high)]
      result.add(Flip(class: "slab", file: name, at: r.at + s.rng.rand(r.len - 1),
        kinds: {sfRecordHeader, sfRecordChecksum}, segId: id, lo: uint64(r.at),
        hi: uint64(r.at)))
    # Its `.ridx`: any byte at all.
    if fileExists(ridxPath(dir, id)):
      let size = int(getFileSize(ridxPath(dir, id)))
      result.add(Flip(class: "ridx", file: extractFilename(ridxPath(dir, id)),
        at: s.rng.rand(size - 1), kinds: {sfRidxHeader, sfRidxChecksum, sfRidxEntry},
        segId: id, lo: 0, hi: high(uint64)))
  # A cell of a committed span.
  var spans: seq[tuple[start: uint64, count: uint16]]
  for span in s.ds.canonicalCellSpans.values: spans.add((span.startIdx, span.count))
  spans.sort()
  if spans.len > 0:
    let span = spans[s.rng.rand(spans.high)]
    result.add(Flip(class: "cells", file: CellsSlabFileName,
      at: int(span.start) * CellBytes + s.rng.rand(int(span.count) * CellBytes - 1),
      kinds: {sfCellInvalid, sfCellGroup, sfCellDigest}, segId: 0,
      lo: span.start * CellBytes, hi: (span.start + uint64(span.count)) * CellBytes - 1))
    let head = inspectCell(s.ds.preadCellAt(span.start))
    result[^1].unprovable = span.count == 1'u16 and head.kind == ckHeadPointer and
      head.theta[0] == ThetaHeadExternalRef
  # Any WAL frame but the very last one, which cannot be told from a torn write.
  var frames: seq[tuple[id: uint32, span: Span]]
  let wals = walSeqs(dir)
  for id in wals:
    var here = walFrames(readFile(dir / walSegmentFileName(id)))
    if id == wals[^1] and here.len > 0: here.setLen(here.len - 1)
    for f in here: frames.add((id, f))
  if frames.len > 0:
    var f = frames[s.rng.rand(frames.high)]
    # Every other time the last frame of a sealed file, the easiest one to take for a tail.
    if wals.len > 1 and s.rng.rand(1) == 0:
      for g in frames:
        if g.id == wals[^2]: f = g
    result.add(Flip(class: "wal", file: walSegmentFileName(f.id),
      at: f.span.at + s.rng.rand(f.span.len - 1), kinds: {sfWalFrame}, segId: f.id,
      lo: uint64(f.span.at), hi: uint64(f.span.at)))
  if fileExists(dir / "index.snap"):
    let size = int(getFileSize(dir / "index.snap"))
    result.add(Flip(class: "snap", file: "index.snap", at: s.rng.rand(size - 1),
      kinds: {sfSnapshot}, segId: 0, lo: uint64(size - 16), hi: uint64(size - 16)))
  for f in result.mitems: f.bit = s.rng.rand(7)

proc expectFinding(s: var Soak, rep: ScrubReport, f: Flip, how: string) =
  let where = how & " after flipping bit " & $f.bit & " of " & f.file & " byte " & $f.at
  for x in rep.findings:
    if x.kind in f.kinds and x.segId == f.segId and x.offset >= f.lo and x.offset <= f.hi:
      return
  s.fail(where & ": not pinpointed, findings " & $rep.findings)

proc bitFlips(s: var Soak) =
  # Damage in what the very last frame commits is, by contract, taken for a torn write and
  # rolled back. One more frame makes every flip below an interior one.
  discard s.post(gokBlob, bytes("after the last commit " & $s.seed & " " & $s.step), false)
  s.ds.syncOrdered()
  let want = fingerprint(s.ds)
  var liveNow: seq[Digest256]
  for oid in s.m.content.keys:
    if s.live(oid): liveNow.add(oid)
  let clean = s.root / "clean"
  let bad = s.root / "bad"
  cloneImage(s.dir, clean)
  for f in s.chooseFlips(clean):
    cloneImage(clean, bad)
    flipBit(bad / f.file, f.at, f.bit)
    let damaged = dirImage(bad)
    let report = scrubDir(bad)
    # The one documented blind spot: an external-reference head carries no check of its own,
    # and the files alone name it only once an `index.snap` lists its span. A reader knows the
    # name, so `reader.scrub` below still has to find it.
    let unnamed = f.unprovable and report.ok
    if unnamed:
      inc stats.unnamed
    else:
      s.expectFinding(report, f, "scrub_dir")
      if cabi.loaded:
        var rep: CScrubReport
        s.check(cabi.scrubDir(bad.cstring, addr rep) == ErrCorruption and rep.findingCount > 0,
                "rocaos_scrub_dir on damaged " & f.class)
        cabi.reportFree(addr rep)
    s.check(dirImage(bad) == damaged, "scrub changed a store with damaged " & f.class)
    inc stats.flips
    inc stats.flipKinds.mgetOrPut(f.class, 0)

    var ds: RoCaosDiskStore
    try:
      ds = openStore(bad)
    except RoCaosCorruptionError:
      s.check(dirImage(bad) == damaged, "refusing open changed a store with damaged " & f.class)
      if cabi.loaded:
        var handle: pointer
        s.check(cabi.open(bad.cstring, 1, SegmentBytes, 0, addr handle) == ErrCorruption,
                "rocaos_open on damaged " & f.class)
        s.check(dirImage(bad) == damaged, "rocaos_open changed a damaged store")
      inc stats.refused
      continue
    # Open went ahead: either the damage is only met lazily, or the file is derived data.
    let where = "damaged " & f.class & " (" & f.file & " byte " & $f.at & " bit " & $f.bit & ")"
    let got = fingerprint(ds)
    s.check(got == want, "silent loss with " & where & ": " & diff(want, got))
    var reported = 0
    for oid in liveNow:
      try:
        let r = ds.read(oid)
        if r.found: s.check(r.body == s.m.content[oid].body, "wrong bytes with " & where)
        else: inc reported
      except RoCaosCorruptionError:
        inc reported
    case f.class
    of "slab", "cells":
      let reader = ds.openSnapshotReader()
      s.expectFinding(reader.scrub(), f, "reader scrub")
      reader.close()
      ds.close()
      let after = dirImage(bad)
      var changed: seq[string]
      for k, v in damaged:
        if k notin after: changed.add("-" & k)
        elif after[k] != v: changed.add("~" & k & " " & $v.len & "->" & $after[k].len)
      for k in after.keys:
        if k notin damaged: changed.add("+" & k)
      s.check(changed.len == 0, "reading changed " & $changed & " of a store with " & where)
      if cabi.loaded:
        var handle, snapshot: pointer
        var rep: CScrubReport
        s.check(cabi.open(bad.cstring, 1, SegmentBytes, 0, addr handle) == 0 and
                cabi.readerOpen(handle, addr snapshot) == 0, "rocaos_reader_open with " & where)
        s.check(cabi.readerScrub(snapshot, addr rep) == ErrCorruption and rep.findingCount > 0,
                "rocaos_reader_scrub with " & where)
        cabi.reportFree(addr rep)
        cabi.readerClose(snapshot)
        s.check(cabi.close(handle, 0) == 0, "rocaos_close")
        s.check(dirImage(bad) == damaged, "the C ABI changed a store with " & where)
      inc stats.lazy
    else:
      s.check(reported == 0, $reported & " objects unreadable with " & where)
      ds.close()
      if f.class == "ridx":
        s.check(readFile(bad / f.file) == readFile(clean / f.file), "rebuilt .ridx differs")
      elif f.class == "snap":
        # Only a complete WAL can replace a damaged snapshot.
        s.check(walSeqs(clean)[0] <= 1'u32, "opened without the only copy of its history")
      elif f.class == "wal":
        s.check(fileExists(clean / "index.snap"), "replayed past damaged WAL")
      inc stats.rebuilt
  removeDir(clean)
  removeDir(bad)

# ---------------------------------------------------------------------------
# Online scrub, hot backup, reopen
# ---------------------------------------------------------------------------

proc checkpoint(s: var Soak) =
  s.checkRoots()
  s.ds.verifyFullDiskContents()
  s.ds.syncOrdered()
  let rep = scrubDir(s.dir)
  s.check(rep.ok, "scrub of an intact store: " & $rep.findings)
  let reader = s.ds.openSnapshotReader()
  let online = reader.scrub()
  s.check(online.ok, "reader scrub of an intact store: " & $online.findings)
  reader.close()

  for oid, meta in s.ds.packObjectLocs:
    if isDeltaKind(meta.rpkKind): inc stats.deltas
  stats.sealed += max(0, slabIds(s.dir).len - 1)

  # Half of the campaigns see a WAL with its whole history, half a checkpointed store.
  s.bitFlips()
  s.powerCut()

  if s.rng.rand(1) == 0:
    let dst = s.root / "backup"
    removeDir(dst)
    discard s.ds.hotBackup(dst)
    let want = fingerprint(s.ds)
    let copyRep = scrubDir(dst)
    s.check(copyRep.ok, "scrub of a backup: " & $copyRep.findings)
    let copy = openStore(dst)
    s.check(fingerprint(copy) == want, "backup differs: " & diff(want, fingerprint(copy)))
    copy.verifyFullDiskContents()
    copy.close()
    removeDir(dst)
    inc stats.backups
    s.bitFlips() # right after a snapshot: the other half

  # Clean reopen (also shows that the cached IBLT prefixes equal freshly built ones).
  let want = fingerprint(s.ds)
  s.ds.close(writeSnapshot = s.rng.rand(2) == 0)
  s.ds = openStore(s.dir)
  s.check(fingerprint(s.ds) == want, "reopen: " & diff(want, fingerprint(s.ds)))
  s.checkRoots()

proc runSeed(seed, steps: int) =
  var s = Soak(seed: seed, rng: initRand(int64(seed) * 104729 + 7))
  s.root = getTempDir() / ("rocaos_soak_" & $getCurrentProcessId() & "_" & $seed)
  s.dir = s.root / "store"
  removeDir(s.root)
  createDir(s.root)
  defer:
    if getEnv("ROCAOS_SOAK_KEEP").len == 0: removeDir(s.root)
  s.ds = openStore(s.dir)
  s.horizon = 4 + s.rng.rand(8)
  s.ds.setCommitHorizon(s.horizon)
  for h in Handles:
    discard s.ds.registerHandle(h, mrArgTreeCurry, 7'u32)
  var run = new(ReaderRun)
  while s.step < steps:
    case s.rng.rand(19)
    of 0 .. 4: s.commitStep()
    of 5 .. 6: discard s.post(gokBlob, s.payload(), s.rng.rand(1) == 0)
    of 7 .. 11: s.workspaceStep()
    of 12 .. 14: s.handleStep()
    of 15 .. 16: s.gcStep()
    of 17: s.ds.writeIndexSnapshot()
    of 18:
      # A new horizon applies from the next GC; what a shorter one reclaimed stays gone.
      let next = 4 + s.rng.rand(8)
      s.horizon = min(s.horizon, next)
      s.ds.setCommitHorizon(next)
    else: s.ds.syncOrdered()
    inc s.step
    inc stats.ops
    if s.step mod CheckpointEvery == CheckpointEvery div 2:
      s.join(run[])
      s.start(run[])
    if s.step mod CheckpointEvery == 0 or s.step == steps:
      s.join(run[])
      s.checkpoint()
  s.join(run[])
  s.ds.close()

proc main() =
  let steps = parseInt(getEnv("ROCAOS_SOAK_STEPS", $DefaultSteps))
  let one = getEnv("ROCAOS_SOAK_SEED")
  let seeds =
    if one.len > 0: @[parseInt(one)]
    else:
      var all: seq[int]
      for i in 1 .. parseInt(getEnv("ROCAOS_SOAK_SEEDS", $DefaultSeeds)): all.add(i)
      all
  loadCAbi()
  let started = getMonoTime()
  for seed in seeds: runSeed(seed, steps)
  if seeds.len >= DefaultSeeds and steps >= DefaultSteps:
    # A change of the operation mix must not quietly stop exercising part of the engine.
    for class in ["slab", "ridx", "cells", "wal", "snap"]:
      doAssert stats.flipKinds.getOrDefault(class) > 0, "no " & class & " flip"
    doAssert stats.powerCuts > 0 and stats.refused > 0 and stats.lazy > 0 and
      stats.rebuilt > 0 and stats.backups > 0 and stats.merges > 0 and stats.iblt > 0 and
      stats.deltas > 0 and stats.sealed > 0 and stats.readerReads > 0
  echo "  -> powercut soak PASS: seeds=", seeds.len, " steps=", steps, " power_cuts=",
    stats.powerCuts, " flips=", stats.flips, " ", stats.flipKinds, " refused=", stats.refused,
    " lazy=", stats.lazy, " redundant=", stats.rebuilt, " unnamed=", stats.unnamed, " backups=", stats.backups,
    " reader_reads=", stats.readerReads, " merges=", stats.merges, " iblt=", stats.iblt,
    " c_abi=", cabi.loaded,
    " time=", (getMonoTime() - started).inMilliseconds, "ms"

main()

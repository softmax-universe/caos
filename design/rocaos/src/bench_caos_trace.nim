## Deterministic synthetic CAOS-shaped agent trace (canonical SHA-1 Git objects) and the small
## POSIX / timing helpers shared by the replay arms and the scaling harness.
## The trace is generated, not captured production traffic.

import std/[algorithm, json, monotimes, os, posix, random, sets, strutils, tables, times]
import ./[rocaos_crypto, rocaos_deflate, rocaos_store]

type
  TraceObj* = object
    kind*: GitObjectKind
    oid*: Digest160
    body*: seq[byte]

  TraceEdit* = object
    fileId*: int
    body*, prevBody*: seq[byte] ## `prevBody` is empty for the first version of a file
    oid*, prevOid*: Digest160

  TraceStep* = object
    abandoned*: bool ## Speculative attempt: its commit is never reachable from the final head
    edits*: seq[TraceEdit]
    objs*: seq[TraceObj] ## Objects first minted by this step, children before parents

  Trace* = object
    steps*: seq[TraceStep]
    paths*: seq[string]
    finalCommit*, finalTree*: Digest160

  Gitlink* = tuple[path: string, oid: Digest160]

  TreeLeaf = object
    parts: seq[string]
    mode: string
    oid: Digest160

  TreeEnt = tuple[mode, name: string, oid: Digest160]

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

proc toBytes*(s: string): seq[byte] =
  result = newSeq[byte](s.len)
  for i, ch in s:
    result[i] = byte(ord(ch))

proc msSince*(t0: MonoTime): float =
  float((getMonoTime() - t0).inNanoseconds) / 1_000_000.0

proc percentile*(samples: seq[float], p: float): float =
  if samples.len == 0:
    return 0.0
  var s = samples
  s.sort()
  s[min(s.high, int(p * float(s.len)))]

proc latencyJson*(usSamples: seq[float]): JsonNode =
  %*{"samples": usSamples.len,
     "p50_us": percentile(usSamples, 0.50),
     "p95_us": percentile(usSamples, 0.95),
     "p99_us": percentile(usSamples, 0.99)}

proc sampleReads*(pool: seq[TraceObj], targetSamples: int, seed: int64 = 0xCA05'i64): seq[TraceObj] =
  if pool.len == 0 or targetSamples <= 0:
    return @[]
  if targetSamples <= pool.len:
    return pool[0 ..< targetSamples]
  var rng = initRand(seed)
  result = newSeqOfCap[TraceObj](targetSamples)
  for i in 0 ..< targetSamples:
    result.add(pool[rng.rand(pool.high)])

proc oidOf*(kind: GitObjectKind, body: openArray[byte]): Digest160 =
  narrowOid160(gitObjectKey(gitKindString(kind), body, true).digest)

proc framed*(kind: GitObjectKind, body: openArray[byte]): seq[byte] =
  gitObjectKey(gitKindString(kind), body, true).rawObj

proc fsyncPath(path: string) =
  let fd = posix.open(path.cstring, O_RDONLY)
  if fd < 0:
    raiseOSError(osLastError(), "open for fsync failed: " & path)
  if posix.fsync(fd) != 0:
    raiseOSError(osLastError(), "fsync failed: " & path)
  discard posix.close(fd)

proc syncDir*(path: string, fsyncs: var int) =
  fsyncPath(path)
  inc fsyncs

proc appendSync*(fd: cint, data: openArray[byte]) =
  if data.len == 0:
    return
  var off = 0
  while off < data.len:
    let n = posix.write(fd, unsafeAddr data[off], data.len - off)
    if n <= 0:
      raiseOSError(osLastError(), "write failed")
    off += int(n)

proc fsyncFd*(fd: cint, fsyncs: var int) =
  if posix.fsync(fd) != 0:
    raiseOSError(osLastError(), "fsync failed")
  inc fsyncs

proc openAppend*(path: string): cint =
  result = posix.open(path.cstring, O_WRONLY or O_CREAT or O_APPEND, 0o644)
  if result < 0:
    raiseOSError(osLastError(), "open failed: " & path)

# ---------------------------------------------------------------------------
# Loose object store: one zlib file per object, temp write -> fsync -> rename
# ---------------------------------------------------------------------------

proc loosePath*(objectsDir: string, oid: Digest160): string =
  let hex = digest160ToHex(oid)
  objectsDir / hex[0 .. 1] / hex[2 .. ^1]

proc looseWrite*(objectsDir: string, oid: Digest160, raw: openArray[byte],
                 durable: bool, fsyncs: var int): string =
  ## Returns the fanout directory, which the caller must `syncDir` to make the rename durable.
  let path = loosePath(objectsDir, oid)
  result = parentDir(path)
  if fileExists(path):
    return
  if not dirExists(result):
    createDir(result)
    if durable:
      syncDir(objectsDir, fsyncs)
  let tmp = result / "tmp_obj_bench"
  let data = zlibCompress(raw)
  let fd = posix.open(tmp.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o644)
  if fd < 0:
    raiseOSError(osLastError(), "open failed: " & tmp)
  appendSync(fd, data)
  if durable:
    fsyncFd(fd, fsyncs)
  discard posix.close(fd)
  moveFile(tmp, path)

proc looseRead*(objectsDir: string, oid: Digest160): seq[byte] =
  ## Framed Git object `"<type> <len>\0<body>"`.
  let packed = toBytes(readFile(loosePath(objectsDir, oid)))
  doAssert zlibDecompress(packed, 64 * 1024 * 1024, result), "corrupt loose object"

# ---------------------------------------------------------------------------
# Trace generation
# ---------------------------------------------------------------------------

const Words = [
  "proc", "return", "agent", "tool", "result", "status", "error", "path", "config", "value",
  "stream", "commit", "tree", "object", "if", "for", "let", "var", "=", "(", ")", ":", "\n",
  "\n  ", "true", "false", "retry", "timeout", "model", "token", "step", "argument"]

proc makeText*(rng: var Rand, n: int): seq[byte] =
  result = newSeqOfCap[byte](n + 16)
  while result.len < n:
    for ch in Words[rng.rand(Words.high)]:
      result.add(byte(ord(ch)))
    result.add(byte(ord(' ')))
    if rng.rand(5) == 0:
      for ch in $rng.rand(1_000_000):
        result.add(byte(ord(ch)))
  result.setLen(n)

proc pickSize(rng: var Rand): int =
  let u = rng.rand(99)
  if u < 45: rng.rand(16 .. 256)
  elif u < 80: rng.rand(257 .. 2048)
  elif u < 97: rng.rand(2049 .. 8192)
  else: rng.rand(8193 .. 32768)

proc localizedEdit(rng: var Rand, cur: seq[byte]): seq[byte] =
  let pos = rng.rand(0 .. cur.len - 1)
  let del = min(cur.len - pos, rng.rand(0 .. 40))
  let ins = makeText(rng, rng.rand(8 .. 48))
  result = newSeqOfCap[byte](cur.len + ins.len)
  for i in 0 ..< pos: result.add(cur[i])
  result.add(ins)
  for i in pos + del ..< cur.len: result.add(cur[i])

proc emit(objs: var seq[TraceObj], seen: var HashSet[Digest160],
          kind: GitObjectKind, body: seq[byte]): Digest160 =
  result = oidOf(kind, body)
  if result notin seen:
    seen.incl(result)
    objs.add(TraceObj(kind: kind, oid: result, body: body))

proc buildTree(leaves: seq[TreeLeaf], depth: int, objs: var seq[TraceObj],
               seen: var HashSet[Digest160]): Digest160 =
  var ents: seq[TreeEnt]
  var groups = initOrderedTable[string, seq[TreeLeaf]]()
  for leaf in leaves:
    if leaf.parts.len == depth + 1:
      ents.add((leaf.mode, leaf.parts[depth], leaf.oid))
    else:
      groups.mgetOrPut(leaf.parts[depth], @[]).add(leaf)
  for name, sub in groups:
    let child = buildTree(sub, depth + 1, objs, seen)
    ents.add(("40000", name, child))
  ents.sort(proc(a, b: TreeEnt): int = gitTreeEntryCmp(a.mode, a.name, b.mode, b.name))
  var body: seq[byte]
  for e in ents:
    body.add(toBytes(e.mode & " " & e.name & "\x00"))
    for b in e.oid: body.add(b)
  emit(objs, seen, gokTree, body)

proc buildRootTree*(paths: seq[string], blobOids: seq[Digest160], links: seq[Gitlink],
                    objs: var seq[TraceObj], seen: var HashSet[Digest160]): Digest160 =
  var leaves: seq[TreeLeaf]
  for i, p in paths:
    leaves.add(TreeLeaf(parts: p.split('/'), mode: "100644", oid: blobOids[i]))
  for link in links:
    leaves.add(TreeLeaf(parts: link.path.split('/'), mode: "160000", oid: link.oid))
  buildTree(leaves, 0, objs, seen)

proc emitCommit*(tree: Digest160, parent: Digest160, hasParent: bool, n: int,
                 objs: var seq[TraceObj], seen: var HashSet[Digest160]): Digest160 =
  var text = "tree " & digest160ToHex(tree) & "\n"
  if hasParent:
    text.add("parent " & digest160ToHex(parent) & "\n")
  let ident = "Bench <bench@rocaos.invalid> " & $(1_700_000_000 + n) & " +0000"
  text.add("author " & ident & "\ncommitter " & ident & "\n\nstep " & $n & "\n")
  emit(objs, seen, gokCommit, toBytes(text))

proc gitlinkOid(tag: string): Digest160 =
  sha1Digest(toBytes("external submodule commit " & tag))

proc initialLinks*(): seq[Gitlink] =
  for top in ["agents", "runs", "src"]:
    result.add((top & "/vendor_sdk", gitlinkOid(top & " v0")))

proc generateTrace*(nSteps: int, seed: int64 = 0x4A11'i64): tuple[trace: Trace, links: seq[seq[Gitlink]]] =
  ## `links[i]` holds the gitlinks in force after step `i` (needed to re-export its tree).
  var rng = initRand(seed)
  var paths: seq[string]
  for top in ["agents", "runs", "src"]:
    for a in 0 .. 1:
      for b in 0 .. 1:
        for c in 0 .. 1:
          for f in 0 .. 2:
            paths.add(top & "/a" & $a & "/b" & $b & "/c" & $c & "/f" & $f & ".txt")
  result.trace.paths = paths

  var bodies = newSeq[seq[byte]](paths.len)
  var oids = newSeq[Digest160](paths.len)
  var links = initialLinks()
  var seen = initHashSet[Digest160]()
  var head, headTree: Digest160
  var hasHead = false

  for n in 0 ..< nSteps:
    # An exploration burst mid-trace leaves contiguous garbage for segment compaction.
    let burst = n > 0 and n >= nSteps div 2 and n < nSteps div 2 + max(2, nSteps div 20)
    let attempts = if n > 0 and (burst or n mod 7 == 0): 2 else: 1
    for attempt in 0 ..< attempts:
      var step = TraceStep(abandoned: attempt + 1 < attempts)
      var touched: seq[int]
      if n == 0:
        for i in 0 ..< paths.len: touched.add(i)
      else:
        let leafDir = rng.rand(0 ..< paths.len div 3)
        let u = rng.rand(99)
        let count = if u < 20: 1 elif u < 75: 2 else: 3
        var slots = @[0, 1, 2]
        rng.shuffle(slots)
        for k in 0 ..< count:
          touched.add(leafDir * 3 + slots[k])
        if rng.rand(99) < 15:
          let other = (leafDir * 3 + paths.len div 3 + rng.rand(0 ..< paths.len div 3)) mod paths.len
          if other notin touched:
            touched.add(other)

      var stepBodies = bodies
      var stepOids = oids
      for id in touched:
        var next: seq[byte]
        if n == 0:
          next = makeText(rng, pickSize(rng))
        elif step.abandoned and burst:
          next = makeText(rng, rng.rand(4096 .. 8192))
        else:
          next = localizedEdit(rng, bodies[id])
        let oid = emit(step.objs, seen, gokBlob, next)
        step.edits.add(TraceEdit(fileId: id, body: next, prevBody: bodies[id],
                                 oid: oid, prevOid: oids[id]))
        stepBodies[id] = next
        stepOids[id] = oid

      if not step.abandoned and n > 0 and n mod 25 == 0:
        links[n mod links.len].oid = gitlinkOid("bump " & $n)
      let tree = buildRootTree(paths, stepOids, links, step.objs, seen)
      let commit = emitCommit(tree, head, hasHead, n * 2 + attempt, step.objs, seen)
      if not step.abandoned:
        bodies = stepBodies
        oids = stepOids
        head = commit
        headTree = tree
        hasHead = true
      result.trace.steps.add(step)
      result.links.add(links)

  result.trace.finalCommit = head
  result.trace.finalTree = headTree

proc traceShape*(trace: Trace): JsonNode =
  var blobs, trees, commits, smallBlobs, bytes, edits, abandoned = 0
  for step in trace.steps:
    edits += step.edits.len
    if step.abandoned: inc abandoned
    for o in step.objs:
      bytes += o.body.len
      case o.kind
      of gokBlob:
        inc blobs
        if o.body.len <= 2048: inc smallBlobs
      of gokTree: inc trees
      of gokCommit: inc commits
  let total = blobs + trees + commits
  %*{"source": "deterministic synthetic agent trace with canonical SHA-1 Git objects (not captured production traffic)",
     "steps": trace.steps.len, "abandoned_attempt_steps": abandoned,
     "files_in_working_tree": trace.paths.len, "path_depth": 5, "logical_file_writes": edits,
     "git_objects": total, "blobs": blobs, "trees": trees, "commits": commits,
     "tree_fraction_of_objects": float(trees) / float(max(1, total)),
     "blob_fraction_le_2kib": float(smallBlobs) / float(max(1, blobs)),
     "object_body_bytes": bytes}

proc headObjects*(trace: Trace): seq[TraceObj] =
  ## Blobs and trees reachable from the final root tree: the read set all four arms share.
  var byOid = initTable[Digest160, TraceObj]()
  for step in trace.steps:
    for o in step.objs:
      byOid[o.oid] = o
  var seen = initHashSet[Digest160]()
  var stack = @[trace.finalTree]
  while stack.len > 0:
    let oid = stack.pop()
    if oid in seen or oid notin byOid: # gitlink targets are not stored
      continue
    seen.incl(oid)
    let o = byOid[oid]
    result.add(o)
    if o.kind == gokTree:
      var pos = 0
      while pos < o.body.len:
        while o.body[pos] != 0'u8: inc pos
        var child: Digest160
        for i in 0 ..< 20: child[i] = o.body[pos + 1 + i]
        pos += 21
        stack.add(child)

proc historicalObjects*(trace: Trace): seq[TraceObj] =
  ## Stored commits, trees, and superseded blobs NOT reachable from the final root tree.
  let heads = headObjects(trace)
  var headSet = initHashSet[Digest160]()
  for h in heads:
    headSet.incl(h.oid)
  var seen = initHashSet[Digest160]()
  for step in trace.steps:
    for o in step.objs:
      if o.oid notin headSet and o.oid notin seen:
        seen.incl(o.oid)
        result.add(o)

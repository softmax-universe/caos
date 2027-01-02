# Included by `rocaos_reader.nim`: store diagnostics computed from a snapshot reader alone
# (`docs/READER_DOCTOR.md`). Nothing is written, no lock is taken, no read leaves a touch, and
# the store is not used, so a writer goes on undisturbed.

const
  MaxDoctorErrors = 64
  DoctorCompactRatio = 0.5 ## The default of `rocaos compact`

type
  DoctorSegment* = object
    segId*: uint32
    bytes*, liveBytes*, tombstonedBytes*: uint64
    deadBytes*: uint64 ## Records of reclaimed objects and superseded copies
    cold*: bool        ## Has a mapped `.ridx`

  DoctorReport* = object
    liveObjects*, tombstonedObjects*, reclaimedObjects*: int ## Objects with a pack record
    coldTierObjects*: int
    segments*: seq[DoctorSegment]
    walSegments*, walTailFrames*: int
    walBytes*: uint64
    indexSnapshot*: bool
    cellsBytes*, cellsAllocatedBytes*: uint64
    cellsReclaimableBytes*: uint64 ## Committed cells nothing points at
    commitHorizon*: int
    shallow*: bool
    wouldTombstone*: int        ## Live objects that GC stage 1 would tombstone
    tombstonedUnreachable*: int ## Tombstoned ones that stage 2 reclaims once their grace is over
    segmentsCompactable*: int
    reclaimableBytes*: uint64   ## Dead bytes of the compactable segments
    scrubbed*: bool
    scrub*: ScrubReport
    errors*: seq[string] ## Why part of the report is missing, or a broken reference

  DoctorState = enum
    dsMissing, dsLive, dsTombstoned

  DoctorObject = object
    state: DoctorState
    kind: GitObjectKind

func healthy*(d: DoctorReport): bool =
  d.scrub.findings.len == 0 and d.errors.len == 0

func isHandleDelta(rpkKind: uint8): bool =
  ## A delta a handle wrote: the one record kind whose base GC keeps. The deltas behind
  ## `/object` are storage only and keep nothing reachable.
  (rpkKind and 0x9F'u8) == 1'u8

proc fail(d: var DoctorReport, msg: string) =
  if d.errors.len < MaxDoctorErrors: d.errors.add(msg)

proc doctorRecords(r: RoCaosSnapshotReader, d: var DoctorReport,
                   objects: var Table[Digest256, DoctorObject],
                   pinnedBases: var HashSet[Digest256]) =
  ## Every object of the snapshot, and what each segment's current records hold.
  var bySeg = initTable[uint32, int]()
  for e in r.extents:
    bySeg[e.segId] = d.segments.len
    d.segments.add(DoctorSegment(segId: e.segId, bytes: e.bytes))
  for view in r.sealed:
    if view.index.segId in bySeg:
      d.segments[bySeg[view.index.segId]].cold = true

  var seen = initHashSet[Digest256]()

  proc note(d: var DoctorReport, pinned: var HashSet[Digest256], obj: DoctorObject,
            segId: uint32, recBytes: int, rpkKind: uint8, base: Digest256) =
    let at = bySeg.getOrDefault(segId, -1)
    if at < 0: return
    if obj.state != dsMissing and isHandleDelta(rpkKind):
      pinned.incl(base)
    if isHandleDelta(rpkKind): ## not a Git object record, in use
      d.segments[at].liveBytes += uint64(recBytes)
      return
    case obj.state
    of dsLive:
      inc d.liveObjects
      d.segments[at].liveBytes += uint64(recBytes)
    of dsTombstoned:
      inc d.tombstonedObjects
      d.segments[at].tombstonedBytes += uint64(recBytes)
    of dsMissing:
      inc d.reclaimedObjects
    if obj.state != dsMissing and d.segments[at].cold:
      inc d.coldTierObjects

  for oid, obj in r.objects:
    let o = DoctorObject(kind: obj.kind,
                         state: if obj.lifecycle == olcLive: dsLive else: dsTombstoned)
    objects[oid] = o
    seen.incl(oid)
    r.packLocs.withValue(oid, meta):
      note(d, pinnedBases, o, meta.segId, meta.recBytes, meta.rpkKind, meta.baseOid)
    do:
      let hit = r.findSealed(oid, {RidxRecordOnly, RidxLive, RidxTombstoned})
      if hit.view >= 0:
        let index = r.sealed[hit.view].index
        let e = index.file.entry(hit.entry)
        note(d, pinnedBases, o, index.segId, int(e.storedLen), e.kind, e.baseKey)
  for oid, meta in r.packLocs:
    if not seen.containsOrIncl(oid):
      note(d, pinnedBases, DoctorObject(), meta.segId, meta.recBytes, meta.rpkKind, meta.baseOid)
  for view in r.sealed: # newest first
    for i in 0 ..< view.index.file.len:
      let state = view.index.state(i)
      if state == RidxStale: continue
      let e = view.index.file.entry(i)
      if seen.containsOrIncl(e.key): continue
      var o = DoctorObject(kind: kindOfRecord(e.kind))
      if state != RidxRecordOnly:
        o.state = if state == RidxLive: dsLive else: dsTombstoned
        objects[e.key] = o
      note(d, pinnedBases, o, view.index.segId, int(e.storedLen), e.kind, e.baseKey)
  for view in r.sealed: # ids that only superseded or forgotten records name
    for i in 0 ..< view.index.file.len:
      if view.index.state(i) == RidxStale and not seen.containsOrIncl(view.index.file.key(i)):
        inc d.reclaimedObjects
  for _, blob in r.cellBlobs:
    if blob.isDelta: pinnedBases.incl(blob.baseOid)

  for seg in d.segments.mitems:
    let used = seg.liveBytes + seg.tombstonedBytes
    seg.deadBytes = if seg.bytes > used: seg.bytes - used else: 0'u64

proc doctorBody(r: RoCaosSnapshotReader, oid: Digest256, d: var DoctorReport,
                body: var seq[byte]): bool =
  var kind: GitObjectKind
  var raw: seq[byte]
  var res: tuple[live, ok: bool]
  try:
    res = r.loadObject(oid, kind, raw, touch = false, anyState = true)
  except CatchableError as e:
    d.fail("cannot read " & oidHex(oid) & ": " & e.msg)
    return false
  if not res.ok:
    d.fail("unreadable or damaged object " & oidHex(oid))
    return false
  let nul = raw.find(0'u8)
  body = raw[nul + 1 .. ^1]
  true

proc doctorReachable(r: RoCaosSnapshotReader, d: var DoctorReport,
                     objects: Table[Digest256, DoctorObject]): HashSet[Digest256] =
  ## The closure GC would compute (`collectReachableGitClosure`), from the snapshot's refs and
  ## handle / workspace roots.
  type Commit = tuple[tree: Digest256, parents: seq[Digest256]]
  var commits = initTable[Digest256, Commit]()

  proc commit(d: var DoctorReport, oid: Digest256): Commit =
    if oid in commits: return commits.getOrDefault(oid)
    if oid in objects and objects.getOrDefault(oid).kind == gokCommit:
      var body: seq[byte]
      var err: string
      if r.doctorBody(oid, d, body) and
         not parseGitCommitBody(body, result.tree, result.parents, err, isSha1Key(oid)):
        d.fail("malformed commit " & oidHex(oid) & ": " & err)
      commits[oid] = result

  var stack = r.gcRoots
  var bounded, full: seq[Digest256]
  for key, target in r.refs:
    if target notin objects:
      d.fail("ref " & key.replace(Sha1RefPrefix, "sha1:") & " points to missing object " &
             oidHex(target))
    if r.horizon <= 0: stack.add(target)
    else:
      case commitRefClass(key)
      of crcBounded: bounded.add(target)
      of crcExact: stack.add(target)
      of crcFull: full.add(target)
  if r.horizon > 0:
    var seen = initHashSet[Digest256]()
    while full.len > 0:
      let oid = full.pop()
      if not seen.containsOrIncl(oid):
        stack.add(oid)
        full.add(commit(d, oid).parents)
    var level = bounded
    var near = initHashSet[Digest256]()
    for depth in 0 .. r.horizon:
      var next: seq[Digest256]
      for oid in level:
        if not near.containsOrIncl(oid):
          stack.add(oid)
          if depth < r.horizon:
            next.add(commit(d, oid).parents)
      if next.len == 0: break
      level = next

  while stack.len > 0:
    let oid = stack.pop()
    if result.containsOrIncl(oid): continue
    let isBlob = oid notin objects or objects.getOrDefault(oid).kind == gokBlob
    if not isBlob: discard ## as GC: only a blob keeps its delta base reachable
    elif oid in r.cellBlobs:
      r.cellBlobs.withValue(oid, blob):
        if blob.isDelta: stack.add(blob.baseOid)
    elif oid in r.packLocs:
      r.packLocs.withValue(oid, meta):
        if isHandleDelta(meta.rpkKind): stack.add(meta.baseOid)
    else:
      let hit = r.findSealed(oid, {RidxRecordOnly, RidxLive, RidxTombstoned})
      if hit.view >= 0:
        let e = r.sealed[hit.view].index.file.entry(hit.entry)
        if isHandleDelta(e.kind): stack.add(e.baseKey)
    if oid notin objects: continue
    case objects.getOrDefault(oid).kind
    of gokBlob: discard
    of gokTree:
      var body: seq[byte]
      var entries: seq[GitTreeEntry]
      var err: string
      if not r.doctorBody(oid, d, body): continue
      if not parseGitTreeBody(body, entries, err, isSha1Key(oid)):
        d.fail("malformed tree " & oidHex(oid) & ": " & err)
        continue
      for te in entries:
        if te.childOid in objects: stack.add(te.childOid)
        elif te.mode != "160000":
          d.fail("tree " & oidHex(oid) & " references missing " & oidHex(te.childOid))
    of gokCommit:
      let c = commit(d, oid)
      if c.tree != default(Digest256):
        if c.tree in objects: stack.add(c.tree)
        else: d.fail("commit " & oidHex(oid) & " references missing tree " & oidHex(c.tree))
      if r.horizon <= 0:
        for p in c.parents: stack.add(p)

proc doctorFiles(r: RoCaosSnapshotReader, d: var DoctorReport) =
  ## The log as it is on disk now; everything else is as of the reader's open.
  try:
    for kind, path in walkDir(r.dir):
      let name = extractFilename(path)
      if name.startsWith("handles.") and name.endsWith(".wal"):
        inc d.walSegments
        var st: Stat
        if posix.stat(path.cstring, st) == 0: d.walBytes += uint64(st.st_size)
      elif name == "index.snap":
        d.indexSnapshot = true
  except OSError as e:
    d.fail("cannot list the store: " & e.msg)
  d.cellsBytes = r.cellsEnd * uint64(CellBytes)
  var st: Stat
  if posix.fstat(r.cellsFd, st) == 0:
    d.cellsAllocatedBytes = uint64(st.st_blocks) * 512'u64
  var referenced = newSeq[uint64](int((r.cellsEnd + 63) div 64))
  var used = 0'u64
  for (start, count) in r.cellRefs:
    if start >= r.cellsEnd: continue
    for k in start ..< start + min(count, r.cellsEnd - start):
      let bit = 1'u64 shl (k and 63)
      if (referenced[int(k shr 6)] and bit) == 0:
        referenced[int(k shr 6)] = referenced[int(k shr 6)] or bit
        inc used
  d.cellsReclaimableBytes = (r.cellsEnd - used) * uint64(CellBytes)

proc doctor*(r: RoCaosSnapshotReader, fullScrub = true): DoctorReport =
  ## Health and space use of the store as of `r`'s open, with a GC and compaction dry run.
  ## `fullScrub` also verifies every committed byte. Damage is reported, not raised.
  result.walTailFrames = r.tailFrames
  result.commitHorizon = r.horizon
  result.shallow = r.shallow
  r.doctorFiles(result)
  if fullScrub:
    try:
      result.scrub = r.scrub()
      result.scrubbed = true
    except CatchableError as e:
      result.fail("scrub: " & e.msg)
  var objects = initTable[Digest256, DoctorObject]()
  var pinnedBases = initHashSet[Digest256]()
  r.doctorRecords(result, objects, pinnedBases)
  let reachable = r.doctorReachable(result, objects)
  for oid, obj in objects:
    if oid in reachable: continue
    if obj.state == dsTombstoned: inc result.tombstonedUnreachable
    elif obj.kind != gokBlob or oid notin pinnedBases: inc result.wouldTombstone
  for i, seg in result.segments:
    if r.extents[i].sealed and seg.bytes > 0 and
       float(seg.liveBytes + seg.tombstonedBytes) < DoctorCompactRatio * float(seg.bytes):
      inc result.segmentsCompactable
      result.reclaimableBytes += seg.deadBytes

# Included by `rocaos_disk.nim`: the writer's cold tier. A clean object of a sealed, indexed
# segment leaves the four hot tables; its key and location stay in the mapped `.ridx`, and the
# rest of its records is 5 bytes here (a presence mask and a class of lifecycle metadata).

const
  ColdLoc = 0      ## `packObjectLocs`
  ColdBlobLoc = 1  ## `packBlobLocs`
  ColdBlob = 2     ## `packBlobs`
  ColdGit = 3      ## `gitObjects256`
  ColdGraphCacheMax = 4096

proc coldKindOf(rpkKind: uint8): GitObjectKind =
  case fullKindOf(rpkKind)
  of PackKindFullGitTree, PackKindSha1Tree: gokTree
  of PackKindFullGitCommit, PackKindSha1Commit: gokCommit
  else: gokBlob

proc framedEntryBytes(rawLen: int): int =
  ## `packSlabEntryBytes` of a full base blob (`packEntryFramingOverhead` + the bytes).
  var szBytes = 1
  var rem = rawLen shr 4
  while rem > 0:
    inc szBytes
    rem = rem shr 7
  szBytes + 6 + 5 * max(1, (rawLen + 65534) div 65535) + rawLen

proc coldFind(t: ColdTier, key: Digest256, table: int): tuple[seg: ColdSegment, i: int] =
  for k in countdown(t.segs.high, 0):
    let s = t.segs[k]
    let i = s.file.find(key)
    if i >= 0 and (s.mask[i] and (1'u8 shl table)) != 0:
      return (s, i)
  (nil, -1)

proc coldDrop(t: ColdTier, key: Digest256, table: int) =
  let (s, i) = t.coldFind(key, table)
  if s == nil: return
  s.mask[i] = s.mask[i] and not (1'u8 shl table)
  dec t.counts[table]
  if table == ColdGit: t.graph.del(key)

proc coldKeys(t: ColdTier, table: int, dst: var seq[Digest256]) =
  for s in t.segs:
    for i in 0 ..< s.file.len:
      if (s.mask[i] and (1'u8 shl table)) != 0: dst.add(s.file.key(i))

proc coldMeta(s: ColdSegment, i: int): PackRecordMeta =
  let e = s.file.entry(i)
  PackRecordMeta(segId: s.segId, offset: e.offset, recBytes: int(e.storedLen),
                 rpkKind: e.kind, uncompressedLen: int(e.rawLen), baseOid: e.baseKey)

proc coldBlobRecord(t: ColdTier, s: ColdSegment, i: int): PackBlobRecord =
  let e = s.file.entry(i)
  let c = t.classes[s.classOf[i]]
  PackBlobRecord(
    gitBlobOid: e.key, lifecycle: ObjectLifecycle(c.lifecycle), createdEpoch: int(c.blobCreated),
    tombstonedEpoch: int(c.blobTombstoned), lastTouchedEpoch: int(c.blobTouched),
    chainDepth: int(c.chainDepth), uncompressedLen: int(e.rawLen),
    packSlabEntryBytes: (if c.slabEntry: framedEntryBytes(int(e.rawLen)) else: 0),
    hasDiskLoc: true, diskSegId: s.segId, diskRecOffset: e.offset, kind: pskFullBaseBlob)

proc coldGitRecord(t: ColdTier, s: ColdSegment, i: int,
                   edges = true): GitObject256Record =
  ## Tree and commit edges are parsed from the slab record. A record that cannot be read is
  ## corruption, never a missing object: GC must not take it for a leaf.
  let e = s.file.entry(i)
  let c = t.classes[s.classOf[i]]
  let kind = coldKindOf(e.kind)
  result = GitObject256Record(
    oid256: e.key, kind: kind, lifecycle: ObjectLifecycle(c.lifecycle),
    createdEpoch: int(c.gitCreated), tombstonedEpoch: int(c.gitTombstoned),
    lastTouchedEpoch: int(c.gitTouched), uncompressedLen: int(e.rawLen),
    backedByPackBlobs: kind == gokBlob, hasDiskLoc: true, diskSegId: s.segId,
    diskRecOffset: e.offset)
  if kind == gokBlob or not edges or t.load == nil: ## no loader yet: `index.snap` decoding asks kinds only
    return
  t.graph.withValue(e.key, hit):
    result.treeEntries = hit.treeEntries
    result.commitTreeOid = hit.commitTreeOid
    result.commitParents = hit.commitParents
    return
  var body: seq[byte]
  var err = ""
  var ok = t.load(s.segId, e.offset, e.key, body) and
           gitObjectKey(gitKindString(kind), body, isSha1Key(e.key)).digest == e.key
  if ok:
    ok =
      if kind == gokTree: parseGitTreeBody(body, result.treeEntries, err, isSha1Key(e.key))
      else: parseGitCommitBody(body, result.commitTreeOid, result.commitParents, err,
                               isSha1Key(e.key))
  if not ok:
    raise newException(RoCaosCorruptionError,
      "Unreadable sealed " & gitKindString(kind) & " " & oidHex(e.key))
  if t.graph.len >= ColdGraphCacheMax: t.graph.clear()
  t.graph[e.key] = result

proc sameBlob(a, b: PackBlobRecord): bool =
  ## Whether `a` holds nothing that `b` (a cold record, without caches) does not.
  a.kind == pskFullBaseBlob and b.kind == pskFullBaseBlob and not a.payloadLoaded and
    a.gitBlobOid == b.gitBlobOid and a.lifecycle == b.lifecycle and a.refCount == b.refCount and
    a.createdEpoch == b.createdEpoch and a.tombstonedEpoch == b.tombstonedEpoch and
    a.lastTouchedEpoch == b.lastTouchedEpoch and a.chainDepth == b.chainDepth and
    a.uncompressedLen == b.uncompressedLen and a.storedInCellSlabs == b.storedInCellSlabs and
    a.carrierCells.len == 0 and a.packSlabEntryBytes == b.packSlabEntryBytes and
    a.hasDiskLoc == b.hasDiskLoc and a.diskSegId == b.diskSegId and
    a.diskRecOffset == b.diskRecOffset

proc sameGit(a, b: GitObject256Record): bool =
  ## As `sameBlob`; the graph edges of a tree or commit are a function of its id.
  a.oid256 == b.oid256 and a.kind == b.kind and a.lifecycle == b.lifecycle and
    a.createdEpoch == b.createdEpoch and a.tombstonedEpoch == b.tombstonedEpoch and
    a.lastTouchedEpoch == b.lastTouchedEpoch and a.uncompressedLen == b.uncompressedLen and
    a.backedByPackBlobs == b.backedByPackBlobs and not a.isTreeRecipe and
    a.hasDiskLoc == b.hasDiskLoc and a.diskSegId == b.diskSegId and
    a.diskRecOffset == b.diskRecOffset and a.rawContent.len == 0

proc coldSource[V](t: ColdTier, table: int,
                   get: proc(s: ColdSegment, i: int): V,
                   same: proc(a, b: V): bool,
                   peek: proc(s: ColdSegment, i: int): V = nil): ColdSource[V] =
  ColdSource[V](
    count: proc(): int = t.counts[table],
    has: proc(key: Digest256): bool = t.coldFind(key, table).seg != nil,
    get: proc(key: Digest256): V =
      let (s, i) = t.coldFind(key, table)
      doAssert s != nil
      get(s, i),
    peek: proc(key: Digest256): V =
      let (s, i) = t.coldFind(key, table)
      doAssert s != nil
      if peek == nil: get(s, i) else: peek(s, i),
    same: proc(key: Digest256, val: V): bool =
      let (s, i) = t.coldFind(key, table)
      s != nil and same(val, if peek == nil: get(s, i) else: peek(s, i)),
    drop: proc(key: Digest256) = t.coldDrop(key, table),
    addKeys: proc(dst: var seq[Digest256]) = t.coldKeys(table, dst))

proc attachColdTier(t: ColdTier, store: RoCaosStore,
                    locs: var TierTable[PackRecordMeta], blobLocs: var TierTable[PackSlabLoc]) =
  locs.cold = coldSource[PackRecordMeta](t, ColdLoc,
    proc(s: ColdSegment, i: int): PackRecordMeta = coldMeta(s, i),
    proc(a, b: PackRecordMeta): bool = a == b)
  blobLocs.cold = coldSource[PackSlabLoc](t, ColdBlobLoc,
    proc(s: ColdSegment, i: int): PackSlabLoc = (s.segId, s.file.entry(i).offset),
    proc(a, b: PackSlabLoc): bool = a == b)
  store.packBlobs.cold = coldSource[PackBlobRecord](t, ColdBlob,
    proc(s: ColdSegment, i: int): PackBlobRecord = t.coldBlobRecord(s, i), sameBlob)
  store.gitObjects256.cold = coldSource[GitObject256Record](t, ColdGit,
    proc(s: ColdSegment, i: int): GitObject256Record = t.coldGitRecord(s, i), sameGit,
    proc(s: ColdSegment, i: int): GitObject256Record = t.coldGitRecord(s, i, edges = false))

# ---------------------------------------------------------------------------
# Membership
# ---------------------------------------------------------------------------

proc coldSegment(t: ColdTier, segId: uint32): ColdSegment =
  for s in t.segs:
    if s.segId == segId: return s

proc addColdSegment(t: ColdTier, segId: uint32, file: RidxFile): ColdSegment =
  result = ColdSegment(segId: segId, file: file, mask: newSeq[uint8](file.len),
                       classOf: newSeq[uint32](file.len))
  var at = 0
  while at < t.segs.len and t.segs[at].segId < segId: inc at
  t.segs.insert(result, at)

proc classIndex(t: ColdTier, c: ColdClass): uint32 =
  t.classIds.withValue(c, id):
    return id[]
  result = uint32(t.classes.len)
  t.classes.add(c)
  t.classIds[c] = result

proc markCold(t: ColdTier, s: ColdSegment, i: int, class: uint32) =
  ## The caller has removed the key from the hot tables.
  s.classOf[i] = class
  s.mask[i] = (1'u8 shl ColdLoc) or (1'u8 shl ColdBlobLoc) or (1'u8 shl ColdGit)
  inc t.counts[ColdLoc]
  inc t.counts[ColdBlobLoc]
  inc t.counts[ColdGit]
  if coldKindOf(s.file.entry(i).kind) == gokBlob:
    s.mask[i] = s.mask[i] or (1'u8 shl ColdBlob)
    inc t.counts[ColdBlob]

proc coldCandidate(ds: RoCaosDiskStore, key: Digest256, s: ColdSegment, i: int,
                   outClass: var ColdClass): bool =
  ## Whether the hot records of `key` can be rebuilt exactly from entry `i` and a class.
  let st = ds.store
  let want = coldMeta(s, i)
  if isDeltaKind(want.rpkKind) and want.rpkKind == PackKindRefDelta: return false
  var locOk, gitOk = false
  ds.packObjectLocs.hot.withValue(key, meta):
    locOk = meta[] == want
  if not locOk or ds.packBlobLocs.hot.getOrDefault(key) != (s.segId, want.offset):
    return false
  let kind = coldKindOf(want.rpkKind)
  var c: ColdClass
  st.gitObjects256.hot.withValue(key, g):
    gitOk = g.oid256 == key and g.kind == kind and g.lifecycle != olcReclaimed and
      g.backedByPackBlobs == (kind == gokBlob) and not g.isTreeRecipe and g.hasDiskLoc and
      g.diskSegId == s.segId and g.diskRecOffset == want.offset and
      g.uncompressedLen == want.uncompressedLen
    c.lifecycle = uint8(ord(g.lifecycle))
    c.gitCreated = int32(g.createdEpoch)
    c.gitTombstoned = int32(g.tombstonedEpoch)
    c.gitTouched = int32(g.lastTouchedEpoch)
  if not gitOk: return false
  if kind == gokBlob:
    var blobOk = false
    st.packBlobs.hot.withValue(key, b):
      blobOk = b.kind == pskFullBaseBlob and b.gitBlobOid == key and
        uint8(ord(b.lifecycle)) == c.lifecycle and b.refCount == 0 and
        not b.storedInCellSlabs and b.carrierCells.len == 0 and b.hasDiskLoc and
        b.diskSegId == s.segId and b.diskRecOffset == want.offset and
        b.uncompressedLen == want.uncompressedLen and
        (b.packSlabEntryBytes == 0 or
         b.packSlabEntryBytes == framedEntryBytes(want.uncompressedLen))
      c.slabEntry = b.packSlabEntryBytes != 0
      c.chainDepth = int32(b.chainDepth)
      c.blobCreated = int32(b.createdEpoch)
      c.blobTombstoned = int32(b.tombstonedEpoch)
      c.blobTouched = int32(b.lastTouchedEpoch)
    if not blobOk: return false
  elif key in st.packBlobs:
    return false
  outClass = c
  true

proc thawEntry(ds: RoCaosDiskStore, key: Digest256) =
  ## Back to the hot tables.
  if ds.packObjectLocs.cold == nil: return
  if key notin ds.packObjectLocs.hot and key in ds.packObjectLocs:
    discard ds.packObjectLocs.edit(key)
  if key notin ds.packBlobLocs.hot and key in ds.packBlobLocs:
    discard ds.packBlobLocs.edit(key)
  if key notin ds.store.packBlobs.hot and key in ds.store.packBlobs:
    discard ds.store.packBlobs.edit(key)
  if key notin ds.store.gitObjects256.hot and key in ds.store.gitObjects256:
    discard ds.store.gitObjects256.edit(key)

proc shrinkHot[V](t: var TierTable[V]) =
  ## A `Table` keeps its capacity after deletions.
  var small = initTable[Digest256, V](t.hot.len)
  for k, v in t.hot.mpairs: small[k] = move(v)
  t.hot = move(small)

proc evictCold(ds: RoCaosDiskStore) =
  ## Moves every clean sealed object of the hot tables to the cold tier.
  let t = ds.cold
  if t == nil or ds.ridxHold: return
  var moved = 0
  for key in toSeq(ds.packObjectLocs.hot.keys):
    let segId = ds.packObjectLocs.hot[key].segId
    if segId == ds.activeSegId or segId in ds.pinnedHot or segId notin ds.ridxSealed: continue
    var s = t.coldSegment(segId)
    let file = if s == nil: ds.ridxSealed[segId].file else: s.file
    let i = file.find(key)
    if i < 0: continue
    if s == nil: s = t.addColdSegment(segId, file)
    var c: ColdClass
    if ds.coldCandidate(key, s, i, c):
      # Partly cold records (a location moved alone) are overwritten by the hot ones.
      for table in ColdLoc .. ColdGit: t.coldDrop(key, table)
      ds.packObjectLocs.hot.del(key)
      ds.packBlobLocs.hot.del(key)
      ds.store.packBlobs.hot.del(key)
      ds.store.gitObjects256.hot.del(key)
      t.markCold(s, i, t.classIndex(c))
      inc moved
  if moved > 1024 and moved > ds.packObjectLocs.hot.len:
    ds.packObjectLocs.shrinkHot()
    ds.packBlobLocs.shrinkHot()
    ds.store.packBlobs.shrinkHot()
    ds.store.gitObjects256.shrinkHot()

proc thawPartial(ds: RoCaosDiskStore) =
  ## Makes every key wholly cold or wholly hot.
  let t = ds.cold
  if t == nil: return
  var partial: seq[Digest256]
  for s in t.segs:
    for i in 0 ..< s.file.len:
      let m = s.mask[i]
      if m == 0: continue
      var full = (1'u8 shl ColdLoc) or (1'u8 shl ColdBlobLoc) or (1'u8 shl ColdGit)
      if coldKindOf(s.file.entry(i).kind) == gokBlob: full = full or (1'u8 shl ColdBlob)
      if m != full: partial.add(s.file.key(i))
  for key in partial: ds.thawEntry(key)

proc settleCold(ds: RoCaosDiskStore) =
  ## Before `index.snap`.
  ds.evictCold()
  ds.thawPartial()

proc thawSegment(ds: RoCaosDiskStore, segId: uint32) =
  let t = ds.cold
  if t == nil: return
  let s = t.coldSegment(segId)
  if s == nil: return
  for i in 0 ..< s.file.len:
    if s.mask[i] != 0: ds.thawEntry(s.file.key(i))
  for k in countdown(t.segs.high, 0):
    if t.segs[k].segId == segId: t.segs.delete(k)

# ---------------------------------------------------------------------------
# `index.snap` section (flagged by `IndexSnapshotColdFlag`)
# ---------------------------------------------------------------------------

proc putColdSection(dst: var seq[byte], ds: RoCaosDiskStore) =
  let t = ds.cold
  var live: seq[ColdSegment]
  for s in t.segs:
    for m in s.mask:
      if m != 0:
        live.add(s)
        break
  dst.putU32BE(uint32(live.len))
  for s in live:
    let n = s.file.len
    dst.putU32BE(s.segId)
    dst.putU32BE(uint32(n))
    dst.putU64BE(s.file.checksum)
    var bits = newSeq[uint8]((n + 3) div 4) ## 2 bits per entry: 0 hot, 2 live, 3 tombstoned
    var used: seq[uint32]
    var ids: Table[uint32, uint32]
    var runs: seq[tuple[len, class: uint32]]
    for i in 0 ..< n:
      if s.mask[i] == 0: continue
      let global = s.classOf[i]
      if global notin ids:
        ids[global] = uint32(used.len)
        used.add(global)
      let state = if t.classes[global].lifecycle == uint8(ord(olcLive)): RidxLive
                  else: RidxTombstoned
      bits[i shr 2] = bits[i shr 2] or (state shl (2 * (i and 3)))
      if runs.len > 0 and runs[^1].class == ids[global]: inc runs[^1].len
      else: runs.add((1'u32, ids[global]))
    for b in bits: dst.add(b)
    dst.putU32BE(uint32(used.len))
    for global in used:
      let c = t.classes[global]
      dst.add(uint8(c.slabEntry))
      for v in [c.chainDepth, c.blobCreated, c.blobTombstoned, c.blobTouched,
                c.gitCreated, c.gitTombstoned, c.gitTouched]:
        dst.putI32BE(v)
    dst.putU32BE(uint32(runs.len))
    for r in runs:
      dst.putU32BE(r.len)
      dst.putU32BE(r.class)

proc readColdSection(src: openArray[byte], pos: var int, endPos: int, dir: string,
                     segments: Table[uint32, PackSegmentInfo], t: ColdTier): bool =
  ## A `.ridx` that is missing or damaged is rebuilt from its slab, in memory: a refused open
  ## writes nothing. It must be the image the snapshot was written against.
  var segCount: uint32
  if not readU32BE(src, pos, segCount): return false
  for _ in 0'u32 ..< segCount:
    var segId, n, classCount, runCount: uint32
    var sum: uint64
    if not (readU32BE(src, pos, segId) and readU32BE(src, pos, n) and readU64BE(src, pos, sum)):
      return false
    if segId notin segments or not segments[segId].sealed or segments[segId].unlinked or
       t.coldSegment(segId) != nil: return false
    var file = openRidxChecked(ridxPath(dir, segId), segId, sum)
    if file == nil:
      file = ridxFromSlab(packSegmentPath(dir, segId), segId, segments[segId].committedBytes)
    if file == nil or file.checksum != sum or uint32(file.len) != n: return false
    let bitsAt = pos
    pos += (int(n) + 3) div 4
    if pos > endPos or not readU32BE(src, pos, classCount) or
       int64(classCount) * 29 > int64(endPos - pos): return false
    var classes = newSeq[ColdClass](int(classCount))
    for c in classes.mitems:
      c.slabEntry = src[pos] != 0'u8
      inc pos
      for v in [addr c.chainDepth, addr c.blobCreated, addr c.blobTombstoned,
                addr c.blobTouched, addr c.gitCreated, addr c.gitTombstoned, addr c.gitTouched]:
        if not readI32BE(src, pos, v[]): return false
    if not readU32BE(src, pos, runCount) or int64(runCount) * 8 > int64(endPos - pos):
      return false
    let s = t.addColdSegment(segId, file)
    var left, class: uint32
    var runs = 0'u32
    var ids: array[2, seq[uint32]]
    for k in 0 .. 1: ids[k] = newSeq[uint32](int(classCount))
    var known: array[2, seq[bool]]
    for k in 0 .. 1: known[k] = newSeq[bool](int(classCount))
    for i in 0 ..< int(n):
      let state = (src[bitsAt + (i shr 2)] shr (2 * (i and 3))) and 3'u8
      if state == 0'u8: continue
      if state == RidxRecordOnly: return false
      if left == 0'u32:
        if runs == runCount or not readU32BE(src, pos, left) or
           not readU32BE(src, pos, class) or left == 0'u32 or class >= classCount:
          return false
        inc runs
      dec left
      let k = if state == RidxLive: 0 else: 1
      if not known[k][class]:
        var c = classes[class]
        c.lifecycle = uint8(ord(if k == 0: olcLive else: olcTombstoned))
        ids[k][class] = t.classIndex(c)
        known[k][class] = true
      t.markCold(s, i, ids[k][class])
    if left != 0'u32 or runs != runCount: return false
  true

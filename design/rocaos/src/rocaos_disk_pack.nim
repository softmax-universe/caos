# Included by `rocaos_disk.nim`: direct Git Pack v2 ingestion into one write batch.

type
  PackIngestResult* = object
    status*: WriteBatchStatus
    err*: string
    objectCount*: int ## Entries of the pack
    tagCount*: int    ## Of these, annotated tags (stored as blobs: the engine has no tag type)

  PackIngestError = object of CatchableError
    status: WriteBatchStatus

  PackEntry = object
    code: uint8          ## `GitObj*`; a delta takes its base's code once resolved
    data: seq[byte]      ## Object body, or delta bytecode until resolved
    baseOffset: int      ## `OBJ_OFS_DELTA`
    baseOid: Digest256   ## `OBJ_REF_DELTA`
    oid: Digest256
    resolved: bool

proc refusePack(status: WriteBatchStatus, msg: string) {.noreturn, noinline.} =
  var e = newException(PackIngestError, msg)
  e.status = status
  raise e

func packTypeName(code: uint8): string =
  case code
  of GitObjCommit: "commit"
  of GitObjTree: "tree"
  of GitObjTag: "tag"
  else: "blob"

proc parsePackEntries(pack: openArray[byte], sha1: bool,
                      offsets: var Table[int, int]): seq[PackEntry] =
  ## Checks the trailer and the framing, and inflates every entry.
  let hashLen = if sha1: 20 else: 32
  if pack.len < 12 + hashLen:
    refusePack(wbsCorruption, "truncated pack stream")
  let stop = pack.len - hashLen
  var trailerOk = true
  if sha1:
    let want = sha1Digest(pack.toOpenArray(0, stop - 1))
    for i in 0 ..< 20: trailerOk = trailerOk and want[i] == pack[stop + i]
  else:
    let want = sha256Digest(pack.toOpenArray(0, stop - 1))
    for i in 0 ..< 32: trailerOk = trailerOk and want[i] == pack[stop + i]
  if not trailerOk:
    refusePack(wbsCorruption, "pack checksum mismatch or truncated pack stream")
  var pos = 4
  var version, count: uint32
  if pack[0] != byte('P') or pack[1] != byte('A') or pack[2] != byte('C') or pack[3] != byte('K') or
     not readU32BE(pack, pos, version) or version != 2'u32 or not readU32BE(pack, pos, count):
    refusePack(wbsInvalid, "not a Git pack of version 2")
  var total = 0'i64
  for n in 0 ..< int(count):
    let at = pos
    if pos >= stop:
      refusePack(wbsCorruption, "pack holds fewer objects than its header counts")
    var c = pack[pos]
    inc pos
    var ent = PackEntry(code: (c shr 4) and 7'u8)
    var size = uint64(c and 0x0F'u8)
    var shift = 4
    while (c and 0x80'u8) != 0'u8:
      if pos >= stop or shift > 32:
        refusePack(wbsCorruption, "bad object size in pack")
      c = pack[pos]
      inc pos
      size = size or (uint64(c and 0x7F'u8) shl shift)
      shift += 7
    if size > uint64(MaxSlabPayloadBytes):
      refusePack(wbsInvalid, "pack object exceeds MaxSlabPayloadBytes")
    case ent.code
    of GitObjCommit, GitObjTree, GitObjBlob, GitObjTag: discard
    of GitObjOfsDelta:
      var rel: int
      if not readGitOfsDeltaOffset(pack.toOpenArray(0, stop - 1), pos, rel) or
         (at - rel) notin offsets:
        refusePack(wbsCorruption, "OFS_DELTA base is not an earlier pack entry")
      ent.baseOffset = at - rel
    of GitObjRefDelta:
      if pos + hashLen > stop:
        refusePack(wbsCorruption, "truncated REF_DELTA base id")
      for i in 0 ..< hashLen: ent.baseOid[i] = pack[pos + i]
      if sha1:
        var short: Digest160
        for i in 0 ..< 20: short[i] = ent.baseOid[i]
        ent.baseOid = widenOid160(short)
      pos += hashLen
    else:
      refusePack(wbsCorruption, "unknown object type in pack")
    var consumed = 0
    if pos >= stop or
       not zlibDecompressPrefix(pack.toOpenArray(pos, stop - 1), int(size), ent.data, consumed) or
       ent.data.len != int(size):
      refusePack(wbsCorruption, "bad zlib stream in pack entry " & $n)
    pos += consumed
    total += int64(size)
    if total > MaxWriteBatchBytes:
      refusePack(wbsInvalid, "pack exceeds MaxWriteBatchBytes")
    offsets[at] = result.len
    result.add(ent)
  if pos != stop:
    refusePack(wbsCorruption, "data follows the last pack entry")

proc packBaseFromStore(ds: RoCaosDiskStore, oid: Digest256,
                       code: var uint8, body: var seq[byte]): bool =
  ## Also an object staged in the open batch.
  if ds.batch != nil:
    let j = ds.batch.index.getOrDefault(oid, -1)
    if j >= 0:
      code = case ds.batch.objects[j].kind
             of gokBlob: GitObjBlob
             of gokTree: GitObjTree
             of gokCommit: GitObjCommit
      body = ds.batch.objects[j].body
      return true
  if not ds.isStored(oid):
    return false
  let got = ds.getGitObjectKeyed(oid, allowTombstoned = true, countTouch = false)
  if not got.ok:
    refusePack(wbsCorruption, "unreadable stored delta base " & oidHex(oid))
  code = case got.kind
         of gokBlob: GitObjBlob
         of gokTree: GitObjTree
         of gokCommit: GitObjCommit
  body = got.content
  true

proc resolvePackDeltas(ds: RoCaosDiskStore, entries: var seq[PackEntry],
                       offsets: Table[int, int], sha1: bool) =
  ## Bases come from the pack (any order for `REF_DELTA`) or from the store.
  var byOffset = initTable[int, seq[int]]() ## base entry -> waiting deltas
  var byOid = initTable[Digest256, seq[int]]()
  var ready: seq[int]
  var total = 0'i64
  for i, e in entries:
    case e.code
    of GitObjOfsDelta: byOffset.mgetOrPut(offsets[e.baseOffset], @[]).add(i)
    of GitObjRefDelta: byOid.mgetOrPut(e.baseOid, @[]).add(i)
    else:
      entries[i].resolved = true
      total += e.data.len
      ready.add(i)

  template patch(idx: int, baseCode: uint8, base: seq[byte]) =
    let i = idx
    let code = baseCode
    var target: seq[byte]
    if not applyGitDelta(base, entries[i].data, target, MaxSlabPayloadBytes):
      refusePack(wbsCorruption, "invalid delta in pack")
    total += target.len
    if total > MaxWriteBatchBytes:
      refusePack(wbsInvalid, "pack exceeds MaxWriteBatchBytes")
    entries[i].code = code
    entries[i].data = move(target)
    entries[i].resolved = true
    ready.add(i)

  var next = 0
  var base: seq[byte] ## A copy: the base may live in `entries`, which `patch` changes
  while true:
    while next < ready.len:
      let i = ready[next]
      inc next
      let code = entries[i].code
      let digest = gitObjectKey(packTypeName(code), entries[i].data, sha1).digest
      entries[i].oid = digest
      var waiting: seq[int]
      discard byOffset.pop(i, waiting)
      for j in waiting:
        if not entries[j].resolved:
          base = entries[i].data
          patch(j, code, base)
      var named: seq[int]
      discard byOid.pop(digest, named)
      for j in named:
        if not entries[j].resolved:
          base = entries[i].data
          patch(j, code, base)
    # Thin pack: bases that no entry provides.
    var found = false
    for oid in toSeq(byOid.keys):
      var code: uint8
      if ds.packBaseFromStore(oid, code, base):
        var named: seq[int]
        discard byOid.pop(oid, named)
        for j in named: patch(j, code, base)
        found = true
    if not found: break
  for e in entries:
    if not e.resolved:
      refusePack(wbsClosure, "P2 closure violation: missing delta base" &
                 (if e.code == GitObjRefDelta: " " & oidHex(e.baseOid) else: ""))

proc checkPackTag(ds: RoCaosDiskStore, body: seq[byte], sha1: bool,
                  inPack: HashSet[Digest256]) =
  ## `object <id>` must head a tag, and name something that the pack or the store holds.
  let hexLen = if sha1: 40 else: 64
  var hex = ""
  if body.len > 7 + hexLen and body[7 + hexLen] == byte('\n'):
    for i in 0 ..< 7: hex.add(char(body[i]))
    if hex == "object ":
      hex.setLen(0)
      for i in 7 ..< 7 + hexLen: hex.add(char(body[i]))
    else:
      hex.setLen(0)
  var target: Digest256
  var parsed = false
  if sha1:
    var short: Digest160
    parsed = parseHexDigest160(hex, short)
    if parsed: target = widenOid160(short)
  else:
    parsed = parseHexDigest256(hex, target)
  if not parsed:
    refusePack(wbsInvalid, "malformed tag object in pack")
  if target notin inPack and not ds.isStored(target) and
     (ds.batch == nil or target notin ds.batch.index):
    refusePack(wbsClosure, "P2 closure violation: tag references missing object " & oidHex(target))

proc readPack(ds: RoCaosDiskStore, pack: openArray[byte], sha1: bool): seq[PackEntry] =
  ## Every entry resolved and checked; raises `PackIngestError`.
  var offsets = initTable[int, int]()
  result = parsePackEntries(pack, sha1, offsets)
  ds.resolvePackDeltas(result, offsets, sha1)
  var inPack = initHashSet[Digest256]()
  for e in result: inPack.incl(e.oid)
  for e in result:
    if e.code == GitObjTag:
      ds.checkPackTag(e.data, sha1, inPack)

proc stagePack(ds: RoCaosDiskStore, entries: var seq[PackEntry], sha1: bool,
               info: var PackIngestResult) =
  for e in entries.mitems:
    let kind = case e.code
               of GitObjCommit: gokCommit
               of GitObjTree: gokTree
               else: gokBlob
    if e.code == GitObjTag: inc info.tagCount
    if not ds.stageGitObject(kind, e.data, sha1).ok:
      break ## the batch records why
    e.data = @[]

proc ingestGitPack(ds: RoCaosDiskStore, pack: openArray[byte], sha1: bool): PackIngestResult =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if ds.batch != nil:
    return PackIngestResult(status: wbsNoBatch, err: "a write batch is already active")
  var entries: seq[PackEntry]
  try:
    entries = ds.readPack(pack, sha1)
  except PackIngestError as e:
    return PackIngestResult(status: e.status, err: e.msg)

  result.objectCount = entries.len
  discard ds.beginWriteBatch()
  var staged = false
  defer:
    if not staged: ds.batch = nil
  ds.stagePack(entries, sha1, result)
  staged = true
  (result.status, result.err) = ds.commitWriteBatch()

proc batchIngestGitPack(ds: RoCaosDiskStore, pack: openArray[byte],
                        sha1: bool): PackIngestResult =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if ds.batch == nil:
    return PackIngestResult(status: wbsNoBatch, err: "no write batch is active")
  if ds.batch.failStatus != wbsOk:
    return PackIngestResult(status: ds.batch.failStatus,
                            err: "write batch already rolled back: " & ds.batch.failErr)
  var staged = false
  try:
    var entries = ds.readPack(pack, sha1)
    result.objectCount = entries.len
    ds.stagePack(entries, sha1, result)
    staged = true
  except PackIngestError as e:
    ds.failWriteBatch(e.status, e.msg)
    return PackIngestResult(status: e.status, err: e.msg)
  finally:
    # An I/O error must not leave a part of the pack to be committed.
    if not staged and ds.batch.failStatus == wbsOk:
      ds.failWriteBatch(wbsInvalid, "pack could not be read into the batch")
  (result.status, result.err) = (ds.batch.failStatus, ds.batch.failErr)

proc ingestGitPackSha1*(ds: RoCaosDiskStore, pack: openArray[byte]): PackIngestResult =
  ## Stores every object of a Pack v2 stream (also a thin one) in one write batch. Anything but
  ## `wbsOk` means that the store is unchanged; the exceptions of a failure after the commit
  ## (`commitWriteBatch`) mean that the objects are stored.
  ds.checkNotPoisoned()
  ds.ingestGitPack(pack, sha1 = true)

proc ingestGitPackSha256*(ds: RoCaosDiskStore, pack: openArray[byte]): PackIngestResult =
  ds.checkNotPoisoned()
  ds.ingestGitPack(pack, sha1 = false)

proc batchIngestGitPackSha1*(ds: RoCaosDiskStore, pack: openArray[byte]): PackIngestResult =
  ## Stages every object of a pack in the open write batch; thin-pack bases may be stored or
  ## staged. A bad pack rolls the whole batch back, like a refused post.
  ds.checkNotPoisoned()
  ds.batchIngestGitPack(pack, sha1 = true)

proc batchIngestGitPackSha256*(ds: RoCaosDiskStore, pack: openArray[byte]): PackIngestResult =
  ds.checkNotPoisoned()
  ds.batchIngestGitPack(pack, sha1 = false)

# Included by `rocaos_disk.nim`: atomic write batches (`docs/BATCH_COMMIT_AND_PACK_INGEST.md`).
#
# Staged objects and ref updates live only in memory: no read, reader, GC or snapshot sees them.
# Commit checks every expected ref value and `P2` closure over stored and staged objects, makes the
# slab records durable, then one `walPostGitBatch` frame (objects and refs), and only then changes
# the index. A failure before that point leaves the
# index untouched and cuts the files back. A failure after it cannot undo the batch: it raises
# `RoCaosPostCommitError` (maintenance) or `RoCaosPoisonedError` (the index update itself).

const
  MaxWriteBatchBytes* = 2'i64 * 1024 * 1024 * 1024 ## Object bytes one batch may hold in memory
  MaxWriteBatchRefs* = 65536 ## Ref updates one batch may hold

proc inWriteBatch*(ds: RoCaosDiskStore): bool =
  ds != nil and ds.isOpen and ds.batch != nil

proc beginWriteBatch*(ds: RoCaosDiskStore): bool =
  ## From here on `postGitObject160` / `postGitObject256` only stage: the objects can arrive in any
  ## order and become visible and durable together at `commitWriteBatch`, as do the ref updates
  ## staged with `batchCasRef*` / `batchDeleteRef*`. All other writes (`pinGitRef*`, handles,
  ## workspaces, checkpoints, GC) stay immediate. `false` if a batch is already active.
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if ds.batch != nil:
    return false
  ds.batch = WriteBatchState()
  true

proc abortWriteBatch*(ds: RoCaosDiskStore): bool =
  ## Drops everything staged. `false` if no batch is active.
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  result = ds.batch != nil
  ds.batch = nil

proc failWriteBatch(ds: RoCaosDiskStore, status: WriteBatchStatus, err: string) =
  ## Rolls the batch back at once. It stays active, refusing posts, so that the caller's later
  ## posts do not turn into immediate writes; commit reports `err`, and commit or abort end it.
  ds.batch = WriteBatchState(failStatus: status, failErr: err)

proc stageGitObject(ds: RoCaosDiskStore, kind: GitObjectKind, content: openArray[byte],
                    sha1: bool): tuple[ok: bool, oid256: Digest256, hex64: string, err: string] =
  let batch = ds.batch
  if batch.failStatus != wbsOk:
    return (false, default(Digest256), "", "write batch already rolled back: " & batch.failErr)
  var obj = StagedGitObject(kind: kind, oid: gitObjectKey(gitKindString(kind), content, sha1).digest)
  var err: string
  if int64(content.len) > MaxSlabPayloadBytes:
    err = "Git object payload exceeds MaxSlabPayloadBytes"
  elif kind == gokTree:
    discard parseGitTreeBody(content, obj.treeEntries, err, sha1)
  elif kind == gokCommit:
    discard parseGitCommitBody(content, obj.commitTree, obj.commitParents, err, sha1)
  if err.len == 0 and obj.oid notin batch.index:
    if batch.bytes + content.len > MaxWriteBatchBytes:
      err = "write batch exceeds MaxWriteBatchBytes"
    else:
      obj.body = @content
      batch.bytes += content.len
      batch.index[obj.oid] = batch.objects.len
      batch.objects.add(obj)
  if err.len > 0:
    ds.failWriteBatch(wbsInvalid, err)
    return (false, default(Digest256), "", err)
  (true, obj.oid, oidHex(obj.oid), "")

proc rejectWriteBatch*(ds: RoCaosDiskStore, err: string) =
  ## For an update that cannot be staged: rolls the open batch back, like a refused post, so that
  ## a commit cannot publish the rest without it.
  if ds.inWriteBatch and ds.batch.failStatus == wbsOk:
    ds.failWriteBatch(wbsInvalid, err)

proc stageRef(ds: RoCaosDiskStore, refName, keyPrefix: string, op: StagedRefOp):
              tuple[status: WriteBatchStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let batch = ds.batch
  if batch == nil:
    return (wbsNoBatch, "no write batch is active")
  if batch.failStatus != wbsOk:
    return (batch.failStatus, "write batch already rolled back: " & batch.failErr)
  var staged = op
  staged.key = keyPrefix & refName
  var err: string
  if not validRefName(refName):
    err = "invalid ref name"
  elif not op.isDelete and isSha1Key(op.target) != (keyPrefix.len > 0):
    err = "ref target is of the other hash namespace"
  elif staged.key in batch.refKeys:
    err = "ref updated twice in one write batch: " & refName
  elif batch.refOps.len >= MaxWriteBatchRefs:
    err = "write batch exceeds MaxWriteBatchRefs"
  if err.len > 0:
    ds.failWriteBatch(wbsInvalid, err)
    return (wbsInvalid, err)
  batch.refKeys.incl(staged.key)
  batch.refOps.add(staged)
  (wbsOk, "")

proc batchCasRef256*(ds: RoCaosDiskStore, refName: string, target: Digest256,
                     expectedOld: Digest256 = default(Digest256),
                     checkExpectedOld: bool = false): tuple[status: WriteBatchStatus, err: string] =
  ## Stages `pinGitRef256`. The expected value (all-zero: create only) is compared at commit,
  ## and the target may be an object staged in the same batch.
  ds.stageRef(refName, "", StagedRefOp(target: target, expected: expectedOld,
                                       checkExpected: checkExpectedOld))

proc batchDeleteRef256*(ds: RoCaosDiskStore, refName: string,
                        expectedOld: Digest256 = default(Digest256),
                        checkExpectedOld: bool = false):
                        tuple[status: WriteBatchStatus, err: string] =
  ds.stageRef(refName, "", StagedRefOp(isDelete: true, expected: expectedOld,
                                       checkExpected: checkExpectedOld))

proc batchCasRef160*(ds: RoCaosDiskStore, refName: string, target: Digest160,
                     expectedOld: Digest160 = default(Digest160),
                     checkExpectedOld: bool = false): tuple[status: WriteBatchStatus, err: string] =
  ds.stageRef(refName, Sha1RefPrefix,
              StagedRefOp(target: widenOid160(target), checkExpected: checkExpectedOld,
                          expected: (if expectedOld == default(Digest160): default(Digest256)
                                     else: widenOid160(expectedOld))))

proc batchDeleteRef160*(ds: RoCaosDiskStore, refName: string,
                        expectedOld: Digest160 = default(Digest160),
                        checkExpectedOld: bool = false):
                        tuple[status: WriteBatchStatus, err: string] =
  ds.stageRef(refName, Sha1RefPrefix,
              StagedRefOp(isDelete: true, checkExpected: checkExpectedOld,
                          expected: (if expectedOld == default(Digest160): default(Digest256)
                                     else: widenOid160(expectedOld))))

proc validateBatchRefs(ds: RoCaosDiskStore, batch: WriteBatchState):
                       tuple[status: WriteBatchStatus, err: string] =
  ## Against the refs as they are now: nothing else writes until the commit is applied.
  for op in batch.refOps:
    let name = if op.key.startsWith(Sha1RefPrefix): op.key[Sha1RefPrefix.len .. ^1] else: op.key
    let present = op.key in ds.store.gitRefs256
    if op.isDelete and not present: ## as the immediate delete: before the expected value
      return (wbsRefNotFound, "ref not found: " & name)
    if op.checkExpected:
      let matches =
        if op.expected == default(Digest256): not present and not op.isDelete
        else: present and ds.store.gitRefs256[op.key] == op.expected
      if not matches:
        return (wbsRefConflict, "CAS conflict on ref " & name)
    if not op.isDelete and op.target notin batch.index and
         (op.target notin ds.store.gitObjects256 or
          ds.store.gitObjects256.peek(op.target).lifecycle == olcReclaimed):
      return (wbsClosure, "P2 closure violation: ref target missing or reclaimed: " & name)
  (wbsOk, "")

proc postGitObjectKeyed(ds: RoCaosDiskStore, kind: GitObjectKind, content: openArray[byte],
                        sha1: bool): tuple[ok: bool, oid256: Digest256, hex64: string, err: string] =
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if ds.batch != nil:
    return ds.stageGitObject(kind, content, sha1)
  ds.postGitObjectNow(kind, content, sha1)

proc dependencyOrder(batch: WriteBatchState): seq[int] =
  ## Staged objects with everything they reference ahead of them. Iterative: histories are deep,
  ## and content addressing rules out cycles.
  result = newSeqOfCap[int](batch.objects.len)
  var done = newSeq[uint8](batch.objects.len) ## 1 = expanded, 2 = emitted
  var stack: seq[int]
  for root in 0 ..< batch.objects.len:
    stack.add(root)
    while stack.len > 0:
      let i = stack[^1]
      if done[i] == 0:
        done[i] = 1
        template need(oid: Digest256) =
          let j = batch.index.getOrDefault(oid, -1)
          if j >= 0 and done[j] == 0: stack.add(j)
        for te in batch.objects[i].treeEntries: need(te.childOid)
        if batch.objects[i].kind == gokCommit:
          need(batch.objects[i].commitTree)
          for p in batch.objects[i].commitParents: need(p)
      else:
        discard stack.pop()
        if done[i] == 1:
          done[i] = 2
          result.add(i)

proc isStored(ds: RoCaosDiskStore, oid: Digest256): bool =
  oid in ds.store.gitObjects256 and ds.store.gitObjects256.peek(oid).lifecycle != olcReclaimed

proc validateBatchClosure(ds: RoCaosDiskStore, batch: WriteBatchState): string =
  var kinds = initTable[Digest256, GitObjectKind]()
  for obj in batch.objects: kinds[obj.oid] = obj.kind
  for obj in batch.objects:
    if obj.kind == gokBlob or
       (obj.kind == gokCommit and ds.store.historyShallow and ds.isStored(obj.oid)):
      continue ## a stored shallow boundary commit may be posted again
    var err: string
    if not ds.store.validateParsedGitGraphClosureP2(obj.kind, obj.treeEntries, obj.commitTree,
                                                    obj.commitParents, err, kinds):
      return err

type
  BatchRecord = object
    obj: int
    meta: PackRecordMeta ## Unused when the object is stored already
    depth: int
    isNew: bool

  BatchSegment = object
    segId: uint32
    start: uint64 ## Offset of `bytes` in the segment
    bytes: seq[byte]
    fd: cint

proc truncateAndSeek(fd: cint, size: int64) =
  ftruncateChecked(fd, size)
  fsyncChecked(fd)
  discard seekEndChecked(fd)

proc writeBatchFiles(ds: RoCaosDiskStore, segs: var seq[BatchSegment], frames: seq[byte]) =
  ## Slab data first, then the WAL frames. On failure the files are cut back to where they were.
  let walMark = int64(ds.walSegBytes)
  var written = false
  try:
    for i in 0 ..< segs.len:
      if i > 0:
        let path = packSegmentPath(ds.dir, segs[i].segId)
        segs[i].fd = posix.open(path.cstring, O_RDWR or O_CREAT or O_TRUNC, 0o644)
        if segs[i].fd < 0:
          raiseOSError(osLastError(), "Failed to create next slab segment " & path)
      if segs[i].bytes.len > 0:
        writeAllFd(segs[i].fd, segs[i].bytes)
        fsyncChecked(segs[i].fd)
        inc ds.fsyncCountPack
    if segs.len > 1:
      fsyncDirectory(ds.dir)
    writeAllFd(ds.walFd, frames)
    fsyncChecked(ds.walFd)
    inc ds.fsyncCountWal
    written = true
  finally:
    if not written:
      try:
        truncateAndSeek(ds.walFd, walMark) # first: the WAL must never outlive its slab data
        for i in 1 ..< segs.len:
          if segs[i].fd >= 0:
            discard posix.close(segs[i].fd)
            discard unlinkIdempotent(packSegmentPath(ds.dir, segs[i].segId))
        truncateAndSeek(segs[0].fd, int64(segs[0].start))
        if segs.len > 1:
          fsyncDirectory(ds.dir)
      except CatchableError:
        ds.writePoisoned = true

proc applyBatch(ds: RoCaosDiskStore, batch: WriteBatchState, records: seq[BatchRecord],
                segs: seq[BatchSegment]) =
  ## The in-memory side of a durable batch; replay of `walPostGitBatch` does the same.
  for i in 0 ..< segs.len:
    let endOffset = segs[i].start + uint64(segs[i].bytes.len)
    if i > 0:
      ds.segments[segs[i].segId] = PackSegmentInfo(segId: segs[i].segId, fd: segs[i].fd)
      ds.segments[segs[i - 1].segId].sealed = true
      ds.ridxNoteSealed(segs[i - 1].segId)
      ds.activeSegId = segs[i].segId
      ds.packPath = packSegmentPath(ds.dir, segs[i].segId)
      ds.packFd = segs[i].fd
    ds.segments[segs[i].segId].committedBytes = endOffset
    ds.segments[segs[i].segId].queuedEndOffset = endOffset
    ds.packEndOffset = endOffset
  for i, r in records:
    if i > 0: ds.faultAt(fpApplyBatch) ## with the first record applied and the rest not
    let obj = batch.objects[r.obj]
    if not r.isNew:
      if ds.store.gitObjects256[obj.oid].lifecycle == olcTombstoned or obj.kind != gokBlob:
        discard ds.store.reviveGitObjectClosure(obj.oid)
      if ds.store.probeGitObject256(obj.oid, countTouch = true).epochAdvanced:
        ds.dirtyTouchedInEpoch.incl(obj.oid)
      continue
    discard ds.store.registerDirectGitObject256(
      obj.kind, obj.oid, obj.body, obj.treeEntries, obj.commitTree, obj.commitParents,
      hasDiskLoc = true, diskSegId = r.meta.segId, diskRecOffset = r.meta.offset)
    attachPackRecord(ds.segments, ds.packObjectLocs, ds.packBlobLocs, ds.snapColdSegs,
                     obj.oid, r.meta)
    ds.store.setPackBlobDiskLoc(obj.oid, r.meta.segId, r.meta.offset)
    ds.ridxNoteRecord(r.meta.segId, obj.oid)
    if obj.kind == gokBlob:
      ds.store.packBlobs.edit(obj.oid).chainDepth = r.depth
  for i, op in batch.refOps: ## after the objects: a target may be one of them
    if records.len + i > 0: ds.faultAt(fpApplyBatch)
    if op.isDelete:
      ds.store.gitRefs256.del(op.key)
    else:
      discard ds.store.reviveGitObjectClosure(op.target, ds.store.refParentBudget(op.key))
      ds.store.gitRefs256[op.key] = op.target

proc persistBatch(ds: RoCaosDiskStore, batch: WriteBatchState): string =
  ## `""` once the whole batch is durable and indexed.
  ds.syncOrdered() # earlier unsynced writes: the file ends are now the rollback points
  if ds.walSegId == 0'u32 or ds.walSegBytes >= uint64(ds.maxWalSegmentBytes):
    ds.rollWalSegment() # the legacy `handles.wal` is never appended to

  var segs = @[BatchSegment(segId: ds.activeSegId, start: ds.packEndOffset, fd: ds.packFd)]
  var records: seq[BatchRecord]
  var bodies: seq[seq[byte]] ## `walPostGitObject256` bodies
  var planned = initTable[Digest256, PlannedBase]()
  var candidates = ds.deltaCandidates
  for i in batch.dependencyOrder():
    let obj = batch.objects[i]
    if ds.isStored(obj.oid):
      records.add(BatchRecord(obj: i))
      # Replay has to repeat the revival that `applyBatch` does.
      if obj.kind != gokBlob or ds.store.gitObjects256.peek(obj.oid).lifecycle == olcTombstoned:
        bodies.add(encodeGitReviveBody(obj.kind, obj.oid, obj.body.len))
      continue
    let sha1 = isSha1Key(obj.oid)
    let (rpkKind, payload, baseOid, depth) =
      ds.frameGitRecord(obj.kind, sha1, obj.oid, obj.body, candidates, planned)
    let rec = encodePackDeltaRecord(rpkKind, obj.body.len, obj.oid, baseOid, payload)
    var endOffset = segs[^1].start + uint64(segs[^1].bytes.len)
    if endOffset > 0'u64 and endOffset + uint64(rec.len) > uint64(ds.maxSegmentBytes):
      segs.add(BatchSegment(segId: segs[^1].segId + 1'u32, fd: -1))
      endOffset = 0'u64
    segs[^1].bytes.add(rec)
    planned[obj.oid] = PlannedBase(body: obj.body, depth: depth)
    let loc = (segs[^1].segId, endOffset)
    records.add(BatchRecord(obj: i, depth: depth, isNew: true, meta: PackRecordMeta(
      segId: loc[0], offset: loc[1], recBytes: rec.len, rpkKind: rpkKind,
      uncompressedLen: obj.body.len,
      baseOid: (if isDeltaKind(rpkKind): baseOid else: default(Digest256)))))
    bodies.add(encodeGitPostBody(obj.kind, obj.oid, loc, obj.body.len, rpkKind, payload.len,
                                 depth, baseOid, obj.treeEntries, obj.commitTree,
                                 obj.commitParents))

  var frames: seq[byte]
  var frameCount = 0
  if bodies.len > 0 or batch.refOps.len > 0:
    var body: seq[byte]
    body.putU32BE(uint32(bodies.len))
    for b in bodies:
      body.putU32BE(uint32(b.len))
      body.add(b)
    if batch.refOps.len > 0:
      body.putU32BE(uint32(batch.refOps.len))
      for op in batch.refOps:
        body.add(if op.isDelete: BatchRefDelete else: BatchRefSet)
        body.putString16(op.key)
        if not op.isDelete: body.putBytes32(op.target)
    if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
      return "write batch frame exceeds MaxSlabPayloadBytes"
    for i in 1 ..< segs.len:
      var roll: seq[byte]
      roll.putU32BE(segs[i - 1].segId)
      roll.putU64BE(segs[i - 1].start + uint64(segs[i - 1].bytes.len))
      roll.putU32BE(segs[i].segId)
      frames.add(encodeWalRecordFrame(walRollPackSegment, ds.store.ringKind, ds.store.graceEpochs,
                                      segs[i].segId, 0'u64, ds.cellsEndCount, roll))
      inc frameCount
    frames.add(encodeWalRecordFrame(walPostGitBatch, ds.store.ringKind, ds.store.graceEpochs,
                                    segs[^1].segId, segs[^1].start + uint64(segs[^1].bytes.len),
                                    ds.cellsEndCount, body))
    inc frameCount
    ds.writeBatchFiles(segs, frames)
    ds.walSegBytes += uint64(frames.len)
    ds.walEndOffset = ds.walSegBytes
    ds.walFramesSinceSnapshot += frameCount

  # Committed: every object of the batch is durable, so no failure from here on may read as a
  # rollback.
  try:
    ds.applyBatch(batch, records, segs)
  except Exception as e: # also `Defect`
    ds.poisoned = true
    for i in 1 ..< segs.len: # rolled segments that `close` does not know about yet
      if segs[i].segId notin ds.segments: discard posix.close(segs[i].fd)
    raise newException(RoCaosPoisonedError,
      "write batch is committed, but applying it failed; close and reopen the store: " & e.msg)
  ds.deltaCandidates = candidates
  try:
    if segs.len > 1:
      ds.ridxSealPending()
    when defined(rocaosFaultInjection):
      ds.flushDirtyTouchesToWal() # so that the touches are pending when the flush "fails"
      ds.faultAt(fpPostCommitSync)
    ds.syncOrdered() # touches of objects that were stored already
    if ds.snapshotEveryWalFrames > 0 and ds.walFramesSinceSnapshot >= ds.snapshotEveryWalFrames:
      ds.writeIndexSnapshot()
  except Exception as e:
    raise newException(RoCaosPostCommitError,
      "write batch is committed, but the maintenance after it failed: " & e.msg)

proc commitWriteBatch*(ds: RoCaosDiskStore): tuple[status: WriteBatchStatus, err: string] =
  ## Ends the batch. Anything but `wbsOk` means that nothing of it is stored. On `wbsOk` it is
  ## durable, also with `syncEveryCommit = false`. I/O errors before the commit raise, after the
  ## same rollback; `RoCaosPostCommitError` and `RoCaosPoisonedError` mean that it is stored.
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  if ds.batch == nil:
    return (wbsNoBatch, "no write batch is active")
  let batch = ds.batch
  ds.batch = nil
  if batch.failStatus != wbsOk:
    return (batch.failStatus, batch.failErr)
  if batch.objects.len == 0 and batch.refOps.len == 0:
    return (wbsOk, "")
  let refCheck = ds.validateBatchRefs(batch)
  if refCheck.status != wbsOk:
    return refCheck
  var err = ds.validateBatchClosure(batch)
  if err.len > 0:
    return (wbsClosure, err)
  err = ds.persistBatch(batch)
  if err.len > 0:
    return (wbsInvalid, err)
  (wbsOk, "")

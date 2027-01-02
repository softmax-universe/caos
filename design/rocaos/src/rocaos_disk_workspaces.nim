# Included by `rocaos_disk.nim`: durable workspace operations.

# ---------------------------------------------------------------------------
# 10. Durable `LtWorkspace` Operations, Sub-Handle Mounts, 3-Way Merge, Checkpoint & Rateless IBLT
# ---------------------------------------------------------------------------

proc encodeWorkspaceBatchWalBody(dstId: string, sha1: bool, delta: WorkspaceBatchDelta): seq[byte] =
  result = newSeqOfCap[byte](128 + (delta.putLeaves.len + delta.putMounts.len) * 64)
  result.putString16(dstId)
  result.add(if sha1: 1'u8 else: 0'u8)
  result.putString16(delta.cloneFromWorkspaceId)
  result.putBytes32(delta.expectedFinalStepId)
  result.putU32BE(uint32(delta.delMounts.len))
  for mp in delta.delMounts:
    result.putString16(mp)
  result.putU32BE(uint32(delta.delLeaves.len))
  for lp in delta.delLeaves:
    result.putString16(lp)
  result.putU32BE(uint32(delta.putLeaves.len))
  for item in delta.putLeaves:
    result.putString16(item.path)
    result.putString16(item.mode)
    result.putBytes32(item.oid)
  result.putU32BE(uint32(delta.putMounts.len))
  for item in delta.putMounts:
    result.putString16(item.prefix)
    result.putBytes32(item.childStepId)
    result.putString16(item.childHintId)

proc createWorkspace*(ds: RoCaosDiskStore, workspaceId: string,
                      sha1: bool = false): tuple[status: WorkspaceOpStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let cr = ds.store.createWorkspace(workspaceId, sha1)
  if cr.status != wosOk:
    return (cr.status, cr.err)
  if cr.createdNew:
    ds.flushDirtyTouchesToWal()
    var body: seq[byte]
    body.putString16(workspaceId)
    body.add(if sha1: 1'u8 else: 0'u8)
    ds.queueWalFrame(walCreateWorkspace, body)
    ds.maybeAutoSync()
  (wosOk, "")

proc putWorkspaceLeaf*(ds: RoCaosDiskStore, workspaceId, path, mode: string,
                       oid: Digest256): tuple[status: WorkspaceOpStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let pr = ds.store.putWorkspaceLeaf(workspaceId, path, mode, oid)
  if pr.status != wosOk:
    return pr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(workspaceId)
  body.putString16(path)
  body.putString16(mode)
  body.putBytes32(oid)
  ds.queueWalFrame(walWorkspacePutLeaf, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc deleteWorkspaceLeaf*(ds: RoCaosDiskStore, workspaceId, path: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let dr = ds.store.deleteWorkspaceLeaf(workspaceId, path)
  if dr.status != wosOk:
    return dr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(workspaceId)
  body.putString16(path)
  ds.queueWalFrame(walWorkspaceDeleteLeaf, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc mountWorkspaceSubhandle*(ds: RoCaosDiskStore, parentId, prefix, childId: string): tuple[
    status: WorkspaceOpStatus, childStepId: Digest256, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let mr = ds.store.mountWorkspaceSubhandle(parentId, prefix, childId)
  if mr.status != wosOk:
    return mr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(prefix)
  body.putString16(childId)
  body.putBytes32(mr.childStepId)
  ds.queueWalFrame(walWorkspaceMount, body)
  ds.maybeAutoSync()
  mr

proc unmountWorkspaceSubhandle*(ds: RoCaosDiskStore, parentId, prefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let ur = ds.store.unmountWorkspaceSubhandle(parentId, prefix)
  if ur.status != wosOk:
    return ur
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(prefix)
  ds.queueWalFrame(walWorkspaceUnmount, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc moveWorkspaceMount*(ds: RoCaosDiskStore, parentId, oldPrefix, newPrefix: string): tuple[
    status: WorkspaceOpStatus, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  let mvr = ds.store.moveWorkspaceMount(parentId, oldPrefix, newPrefix)
  if mvr.status != wosOk:
    return mvr
  ds.flushDirtyTouchesToWal()
  var body: seq[byte]
  body.putString16(parentId)
  body.putString16(oldPrefix)
  body.putString16(newPrefix)
  ds.queueWalFrame(walWorkspaceMoveMount, body)
  ds.maybeAutoSync()
  (wosOk, "")

proc tryGetWorkspaceStepId*(ds: RoCaosDiskStore, workspaceId: string,
                            outStepId: var Digest256): WorkspaceOpStatus =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.tryGetWorkspaceStepId(workspaceId, outStepId)

proc getWorkspaceStepId*(ds: RoCaosDiskStore, workspaceId: string): Digest256 =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.getWorkspaceStepId(workspaceId)

proc tryGetWorkspaceLtHash*(ds: RoCaosDiskStore, workspaceId: string,
                            outLtHash: var LtHash1024): WorkspaceOpStatus =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.tryGetWorkspaceLtHash(workspaceId, outLtHash)

proc getWorkspaceLtHash*(ds: RoCaosDiskStore, workspaceId: string): LtHash1024 =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.getWorkspaceLtHash(workspaceId)

proc mergeWorkspaces3Way*(ds: RoCaosDiskStore, baseId, branchAId, branchBId, dstId: string): tuple[
    status: WorkspaceOpStatus, stepId: Digest256, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var disjoint: bool
  var err: string
  let planSt = ds.store.planMergeWorkspaces3Way(baseId, branchAId, branchBId, dstId,
                                                sha1, delta, disjoint, err)
  if planSt != wosOk:
    return (planSt, default(Digest256), err)
  let body = encodeWorkspaceBatchWalBody(dstId, sha1, delta)
  if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
    return (wosInvalidArg, default(Digest256), "3-way merge WAL frame exceeds MaxSlabPayloadBytes")
  let expectedRing =
    if disjoint:
      ltHashMerge3Way(
        ds.store.workspaces[baseId].state.ltHash,
        ds.store.workspaces[branchAId].state.ltHash,
        ds.store.workspaces[branchBId].state.ltHash
      )
    else:
      ltHashZero()
  let appSt = ds.store.applyWorkspaceBatchDelta(dstId, sha1, delta, err)
  if appSt != wosOk:
    return (appSt, default(Digest256), err)
  if disjoint:
    doAssert ds.store.workspaces[dstId].state.ltHash == expectedRing
  ds.flushDirtyTouchesToWal()
  ds.queueWalFrame(walWorkspaceBatchApply, body)
  ds.maybeAutoSync()
  (wosOk, ds.store.workspaces[dstId].state.stepId(), "")

proc checkpointWorkspaceTreeStatus*(ds: RoCaosDiskStore, workspaceId: string): tuple[
    status: WorkspaceOpStatus, root: Digest256, err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var leaves: seq[GitTreeLeaf]
  var sha1: bool
  var err: string
  let colSt = ds.store.collectSplicedWorkspaceLeaves(workspaceId, leaves, sha1, err)
  if colSt != wosOk:
    return (colSt, default(Digest256), err)
  let pub = ds.publishTreeCheckpoint(leaves, sha1)
  if not pub.ok:
    if pub.err.len >= 2 and pub.err[0..1] == "P2":
      return (wosClosure, default(Digest256), pub.err)
    return (wosInvalidArg, default(Digest256), pub.err)
  (wosOk, pub.root, "")

proc checkpointWorkspaceTree*(ds: RoCaosDiskStore, workspaceId: string): tuple[
    ok: bool, root: Digest256, err: string] =
  ds.checkNotPoisoned()
  let res = ds.checkpointWorkspaceTreeStatus(workspaceId)
  (res.status == wosOk, res.root, res.err)

proc encodeWorkspaceRatelessIblt*(ds: RoCaosDiskStore, workspaceId: string,
                                  bucketCount: int,
                                  outWire: var seq[byte],
                                  outErr: var string): WorkspaceOpStatus =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  ds.store.encodeWorkspaceRatelessIblt(workspaceId, bucketCount, outWire, outErr)

proc reconcileWorkspaceRatelessIblt*(ds: RoCaosDiskStore, localId: string,
                                     remoteWireBytes: openArray[byte],
                                     applyToLocal: bool): tuple[
                                       status: WorkspaceOpStatus,
                                       addedCount, removedCount: int,
                                       err: string] =
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  var sha1: bool
  var delta: WorkspaceBatchDelta
  var added, removed: int
  var err: string
  let st = ds.store.planWorkspaceRatelessIbltReconcile(localId, remoteWireBytes,
                                                       sha1, delta, added, removed, err)
  if st != wosOk:
    return (st, 0, 0, err)
  if applyToLocal:
    let body = encodeWorkspaceBatchWalBody(localId, sha1, delta)
    if body.len > MaxSlabPayloadBytes - WalCommonBodyHeaderBytes:
      return (wosInvalidArg, 0, 0, "Rateless IBLT batch WAL frame exceeds MaxSlabPayloadBytes")
    let appSt = ds.store.applyWorkspaceBatchDelta(localId, sha1, delta, err)
    if appSt != wosOk:
      return (appSt, 0, 0, err)
    ds.flushDirtyTouchesToWal()
    ds.queueWalFrame(walWorkspaceBatchApply, body)
    ds.maybeAutoSync()
  (wosOk, added, removed, "")

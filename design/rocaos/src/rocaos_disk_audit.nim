# Included by `rocaos_disk.nim`: `syncOrdered` and the dependency-closure audits.

# ---------------------------------------------------------------------------
# 5. Strict Ordered `ext4` Flush & Dependency-Closure Audits
# ---------------------------------------------------------------------------

proc flushDirtyTouchesToWal(ds: RoCaosDiskStore)
proc writePendingWalFrames(ds: RoCaosDiskStore)
proc rollWalSegment(ds: RoCaosDiskStore)

proc raiseDiskInvariant(msg: string) {.noinline.} =
  raise newException(IOError, msg)

proc checkDiskInvariant(cond: bool, msg: string) {.inline.} =
  if not cond:
    raiseDiskInvariant(msg)

proc raiseDiskCorruption(msg: string) {.noinline.} =
  raise newException(RoCaosCorruptionError, msg)

proc checkNoDiskCorruption(cond: bool, msg: string) {.inline.} =
  if not cond:
    raiseDiskCorruption(msg)

proc syncOrdered*(ds: RoCaosDiskStore) =
  ## Enforces the strict `ext4` ordered crash-closure barrier across rolling slab segments:
  ##   1. Write & `posix.fsync` every dirty `pack_delta.<seg>.slab` segment FIRST,
  ##   2. Write & `posix.fsync` `cells.slab` SECOND,
  ##   3. Write & `posix.fsync` `handles.wal` THIRD (LAST, including queued `P3` touch epochs).
  ds.checkNotPoisoned()
  checkDiskInvariant(ds != nil and ds.isOpen, "RoCaosDiskStore is closed")
  checkDiskInvariant(not ds.writePoisoned,
                     "An earlier write batch could not be rolled back on disk; reopen the store")
  if ds.readOnly:
    return
  ds.flushDirtyTouchesToWal()
  var dirtySegIds: seq[uint32]
  for segId, seg in ds.segments:
    if (not seg.unlinked) and seg.pendingBytes.len > 0:
      dirtySegIds.add(segId)
  dirtySegIds.sort()
  for segId in dirtySegIds:
    var seg = ds.segments[segId]
    writeAllFd(seg.fd, seg.pendingBytes)
    seg.committedBytes += uint64(seg.pendingBytes.len)
    seg.pendingBytes.setLen(0)
    ds.segments[segId] = seg
    fsyncChecked(seg.fd)
    inc ds.fsyncCountPack

  if ds.pendingCellsBytes.len > 0:
    writeAllFd(ds.cellsFd, ds.pendingCellsBytes)
    ds.pendingCellsBytes.setLen(0)
    fsyncChecked(ds.cellsFd)
    inc ds.fsyncCountCells

  if ds.pendingWalBytes.len > 0:
    ds.writePendingWalFrames()

proc totalFsyncCalls*(ds: RoCaosDiskStore): int {.inline.} =
  ds.fsyncCountPack + ds.fsyncCountCells + ds.fsyncCountWal + ds.fsyncCountSnap

proc verifySegmentAccounting*(ds: RoCaosDiskStore) =
  ## The physical record table, the location aliases held by the object index, and the
  ## per-segment live counters that decide what may be unlinked must agree. Part of the full
  ## audit, not of open: stores written by earlier builds may over-count (which only keeps a
  ## segment alive) and have to stay readable.
  ds.checkNotPoisoned()
  let st = ds.store
  var counts = initCountTable[uint32]()
  var byteCounts = initCountTable[uint32]()
  for oid, meta in ds.packObjectLocs:
    checkDiskInvariant(meta.segId in ds.segments and not ds.segments[meta.segId].unlinked,
                       "Physical record references missing/unlinked segment " & oidHex(oid))
    checkDiskInvariant(ds.packBlobLocs.getOrDefault(oid) == (meta.segId, meta.offset),
                       "Physical record location aliases disagree")
    counts.inc(meta.segId)
    byteCounts.inc(meta.segId, meta.recBytes)
    if oid in st.gitObjects256 and st.gitObjects256[oid].lifecycle != olcReclaimed:
      let grec = st.gitObjects256[oid]
      # A cell-backed blob need not name its record; a tree or commit must.
      checkDiskInvariant(
        (grec.kind == gokBlob and not grec.hasDiskLoc) or
        (grec.hasDiskLoc and grec.diskSegId == meta.segId and grec.diskRecOffset == meta.offset),
        "Git object location alias disagrees: " & oidHex(oid))
    if oid in st.packBlobs and st.packBlobs[oid].lifecycle != olcReclaimed and
       not st.packBlobs[oid].storedInCellSlabs:
      let brec = st.packBlobs[oid]
      checkDiskInvariant(brec.hasDiskLoc and brec.diskSegId == meta.segId and
                         brec.diskRecOffset == meta.offset, "Pack blob location alias disagrees")
  for sid, seg in ds.segments:
    checkDiskInvariant(seg.nonReclaimedRecordCount == counts.getOrDefault(sid) and
                       seg.nonReclaimedRecordBytes == int64(byteCounts.getOrDefault(sid)),
                       "Segment live-record accounting disagrees with physical record table: " & $sid)
proc verifyDiskStoreClosure*(ds: RoCaosDiskStore) =
  ## Verifies 100% dependency closure across `gitRefs256`, `gitObjects256`, `packBlobs`,
  ## `objects`, `segments`, and `handles`. Raises catchable `IOError` on any on-disk corruption.
  ds.checkNotPoisoned()
  let st = ds.store
  for oid, brec in st.packBlobs:
    if brec.lifecycle != olcReclaimed:
      if brec.kind == pskGitDelta:
        checkDiskInvariant(
          brec.baseBlobOid in st.packBlobs and
          st.packBlobs[brec.baseBlobOid].lifecycle != olcReclaimed,
          "Delta blob points to missing/reclaimed base blob!"
        )
        var cur = oid
        var hops = 0
        while cur in st.packBlobs and st.packBlobs[cur].kind == pskGitDelta:
          inc hops
          checkDiskInvariant(hops <= MaxGitDeltaChainDepth, "Delta chain exceeds MaxGitDeltaChainDepth")
          cur = st.packBlobs[cur].baseBlobOid
        checkDiskInvariant(
          cur in st.packBlobs and st.packBlobs[cur].lifecycle != olcReclaimed,
          "Delta chain terminates at missing/reclaimed base"
        )

      if brec.hasDiskLoc:
        checkDiskInvariant(
          brec.diskSegId in ds.segments and (not ds.segments[brec.diskSegId].unlinked),
          "PackBlob references missing or unlinked segment " & $brec.diskSegId
        )
        checkDiskInvariant(
          brec.diskRecOffset + uint64(PackMinRecordBytes) <= ds.segments[brec.diskSegId].queuedEndOffset,
          "PackBlob offset out of bounds in segment " & $brec.diskSegId
        )
      elif brec.storedInCellSlabs:
        var hasLiveCarrier = false
        for cc in brec.carrierCells:
          if cc in st.objects and st.objects[cc].lifecycle != olcReclaimed:
            hasLiveCarrier = true
            break
        checkDiskInvariant(hasLiveCarrier, "Cell-backed blob missing non-reclaimed carrier cell")

      if brec.payloadLoaded:
        var checkChainLoaded = true
        var cur = oid
        while cur in st.packBlobs:
          if not st.packBlobs[cur].payloadLoaded:
            checkChainLoaded = false
            break
          if st.packBlobs[cur].kind == pskFullBaseBlob:
            break
          cur = st.packBlobs[cur].baseBlobOid
        if checkChainLoaded:
          let uncompExpected = brec.uncompressedLen
          var resolved: seq[byte]
          checkDiskInvariant(
            st.resolveGitBlobBytes(oid, resolved),
            "Dangling or unresolvable Git delta base for blob " & oidHex(oid)
          )
          checkDiskInvariant(
            resolved.len == uncompExpected,
            "Resolved blob length mismatch for " & oidHex(oid)
          )
          checkDiskInvariant(
            gitObjectKey("blob", resolved, isSha1Key(oid)).digest == oid,
            "Resolved blob hash mismatch for " & oidHex(oid)
          )

  for oid, meta in ds.packObjectLocs:
    if isDeltaKind(meta.rpkKind):
      checkDiskInvariant(
        meta.baseOid in ds.packObjectLocs or
        (meta.rpkKind == PackKindRefDelta and meta.baseOid in st.packBlobs),
        "Delta record lost its base record: " & oidHex(oid)
      )

  for oid, grec in st.gitObjects256:
    if grec.lifecycle != olcReclaimed:
      if grec.hasDiskLoc:
        checkDiskInvariant(
          grec.diskSegId in ds.segments and (not ds.segments[grec.diskSegId].unlinked),
          "GitObject256 references missing/unlinked segment " & $grec.diskSegId
        )
        checkDiskInvariant(
          grec.diskRecOffset + uint64(PackMinRecordBytes) <= ds.segments[grec.diskSegId].queuedEndOffset,
          "GitObject256 offset out of segment bounds"
        )
      if grec.isTreeRecipe:
        checkDiskInvariant(grec.kind == gokTree and not grec.hasDiskLoc and
          st.ensureGitObjectContentLoaded(oid), "Invalid historical tree recipe " & oidHex(oid))
      case grec.kind
      of gokBlob:
        checkDiskInvariant(
          oid in st.packBlobs and st.packBlobs[oid].lifecycle != olcReclaimed,
          "Blob GitObject256 missing backing PackBlobRecord"
        )
      of gokTree:
        for te in grec.treeEntries:
          if te.mode == "160000":
            if te.childOid in st.gitObjects256 and st.gitObjects256[te.childOid].lifecycle != olcReclaimed:
              checkDiskInvariant(
                st.gitObjects256[te.childOid].kind == gokCommit,
                "160000 gitlink targets non-commit object"
              )
          elif te.mode == "40000":
            checkDiskInvariant(
              te.childOid in st.gitObjects256 and
              st.gitObjects256[te.childOid].lifecycle != olcReclaimed and
              st.gitObjects256[te.childOid].kind == gokTree,
              "Tree 40000 entry targets missing or non-tree object"
            )
          else:
            checkDiskInvariant(
              te.childOid in st.gitObjects256 and
              st.gitObjects256[te.childOid].lifecycle != olcReclaimed and
              st.gitObjects256[te.childOid].kind == gokBlob,
              "Tree file entry targets missing or non-blob object"
            )
      of gokCommit:
        checkDiskInvariant(
          grec.commitTreeOid in st.gitObjects256 and
          st.gitObjects256[grec.commitTreeOid].lifecycle != olcReclaimed and
          st.gitObjects256[grec.commitTreeOid].kind == gokTree,
          "Commit targets missing or non-tree root"
        )
        for p in grec.commitParents:
          if st.historyShallow and
             (p notin st.gitObjects256 or st.gitObjects256[p].lifecycle == olcReclaimed):
            continue ## shallow boundary
          checkDiskInvariant(
            p in st.gitObjects256 and
            st.gitObjects256[p].lifecycle != olcReclaimed and
            st.gitObjects256[p].kind == gokCommit,
            "Commit targets missing or non-commit parent"
          )

  for refName, refOid in st.gitRefs256.mpairs:
    checkDiskInvariant(
      refOid in st.gitObjects256 and st.gitObjects256[refOid].lifecycle == olcLive,
      "Pinned Git ref '" & refName & "' points to non-live object " & oidHex(refOid)
    )

  for c, orec in st.objects.mpairs:
    if orec.lifecycle != olcReclaimed:
      if orec.hasDiskCellSpan:
        checkDiskInvariant(
          orec.diskCellCount >= 1'u16 and
          orec.diskCellStartIdx + uint64(orec.diskCellCount) <= ds.cellsEndCount,
          "CanonicalObjectRecord diskCellSpan out of bounds"
        )
      if orec.cellsLoaded:
        checkDiskInvariant(orec.rawCells.len >= 1, "Live/tombstoned object missing rawCells")
        let info = inspectCell(orec.rawCells[0])
        checkDiskInvariant(
          info.validAlphabet and info.integrityOk and info.c == c,
          "Unverified cell detected in store.objects!"
        )

  for hid, h in st.handles.mpairs:
    for path, ent in h.entries.mpairs:
      checkDiskInvariant(ent.canonical in st.objects, "Handle " & hid & " entry missing canonical object: " & path)
      checkDiskInvariant(
        st.objects[ent.canonical].lifecycle == olcLive and
        st.objects[ent.canonical].refCount >= 1,
        "Handle " & hid & " entry points to non-live canonical object: " & path
      )
      if not ds.lastRecovery.usedIndexSnapshot:
        let cInfo = inspectCell(ent.cell)
        checkDiskInvariant(
          cInfo.validAlphabet and cInfo.integrityOk and cInfo.c == ent.canonical,
          "Unverified cell on handle " & hid
        )
      if ent.hasGitBlob:
        checkDiskInvariant(ent.gitBlobOid in st.packBlobs, "Handle entry missing packBlob")
        checkDiskInvariant(
          st.packBlobs[ent.gitBlobOid].lifecycle == olcLive and
          st.packBlobs[ent.gitBlobOid].refCount >= 1,
          "Handle " & hid & " entry points to non-live packBlob: " & path
        )
        checkDiskInvariant(
          ent.gitBlobOid in st.gitObjects256 and
          st.gitObjects256[ent.gitBlobOid].lifecycle == olcLive,
          "Handle " & hid & " entry points to non-live gitObjects256: " & path
        )

    # Verify Two-Gear algebraic ring closure (both sealed AND mid-epoch with pendingDiffs!)
    var checkSolid = h.solidRing
    if h.pendingDiffs.len > 0:
      var netDiffs: seq[RingDiffItem]
      for key, pd in h.pendingDiffs:
        if pd.hadAtLastSeal and pd.hasNow:
          if pd.digestAtLastSeal != pd.digestNow:
            netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
            netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
        elif pd.hadAtLastSeal and not pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
        elif (not pd.hadAtLastSeal) and pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
      applyNetDiffsToSolid(checkSolid, netDiffs)
    checkDiskInvariant(
      projectSolidToLiquid(checkSolid).lanes == h.liquidRing.lanes,
      "Two-Gear ring projection mismatch after recovery on handle " & hid
    )

  proc verifyWorkspaceStateClosure(label: string, wsSt: LtWorkspaceState) =
    checkDiskInvariant(wsSt != nil, "Nil LtWorkspaceState on " & label)
    if wsSt.stepIdValid:
      checkDiskInvariant(
        wsSt.cachedStepId == ltHashStepId(wsSt.ltHash),
        "Cached stepId mismatch on " & label
      )
    var mDepth = 0
    var dErr: string
    checkDiskInvariant(
      st.checkSnapshotMountClosureAndDepth(wsSt, mDepth, dErr),
      "Workspace mount closure failure on " & label & ": " & dErr
    )
    for path, leaf in wsSt.leaves:
      checkDiskInvariant(
        isValidCanonicalGitPath(path) and isValidLeafMode(leaf.mode) and
        isSha1Key(leaf.oid) == wsSt.sha1Namespace,
        "Invalid leaf metadata on " & label & ": " & path
      )
      if leaf.mode == "160000":
        if leaf.oid in st.gitObjects256 and st.gitObjects256[leaf.oid].lifecycle != olcReclaimed:
          checkDiskInvariant(
            st.gitObjects256[leaf.oid].kind == gokCommit,
            "Workspace 160000 gitlink targets non-commit object on " & label
          )
      else:
        checkDiskInvariant(
          leaf.oid in st.gitObjects256 and
          st.gitObjects256[leaf.oid].lifecycle == olcLive and
          st.gitObjects256[leaf.oid].kind == gokBlob,
          "Workspace " & label & " leaf '" & path & "' points to non-live blob " & oidHex(leaf.oid)
        )
    for mPrefix, mVal in wsSt.mounts:
      checkDiskInvariant(
        isValidCanonicalGitPath(mPrefix) and mVal.childStepId in st.pinnedMountSnapshots and
        st.pinnedMountSnapshots[mVal.childStepId].namespaceFits(wsSt.sha1Namespace),
        "Workspace " & label & " mount '" & mPrefix & "' references missing/mismatched snapshot"
      )

  for wid, ws in st.workspaces.mpairs:
    checkDiskInvariant(isValidWorkspaceId(wid) and ws != nil and ws.workspaceId == wid,
                       "Invalid workspace record key: " & wid)
    verifyWorkspaceStateClosure("workspace:" & wid, ws.state)

  let reachableSnaps = st.collectReachablePinnedMountSnapshots(includeLiveFrozenWorkspaces = true)
  for sid in reachableSnaps:
    checkDiskInvariant(sid in st.pinnedMountSnapshots,
                       "Missing reachable pinnedMountSnapshot " & digestToHex(sid))
    let snap = st.pinnedMountSnapshots[sid]
    checkDiskInvariant(snap.frozen and snap.stepId() == sid,
                       "Pinned mount snapshot stepId/frozen invariant broken for " & digestToHex(sid))
    verifyWorkspaceStateClosure("pinnedSnap:" & digestToHex(sid), snap)

proc verifyCleanSnapshotFastClosure(ds: RoCaosDiskStore) =
  ## Fast `O(|handles| + |refs| + |segments|)` invariant verification for an authenticated
  ## `RIS1` snapshot reopen with `0` post-snapshot tail mutations.
  let st = ds.store
  checkDiskInvariant(
    ds.activeSegId in ds.segments and (not ds.segments[ds.activeSegId].unlinked),
    "Active segment missing or marked unlinked in snapshot"
  )
  for refName, refOid in st.gitRefs256.mpairs:
    checkDiskInvariant(
      refOid in st.gitObjects256 and st.gitObjects256[refOid].lifecycle == olcLive,
      "Pinned Git ref '" & refName & "' points to non-live object"
    )
  for hid, h in st.handles.mpairs:
    var checkSolid = h.solidRing
    if h.pendingDiffs.len > 0:
      var netDiffs: seq[RingDiffItem]
      for key, pd in h.pendingDiffs.mpairs:
        if pd.hadAtLastSeal and pd.hasNow:
          if pd.digestAtLastSeal != pd.digestNow:
            netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
            netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
        elif pd.hadAtLastSeal and not pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: -1, valueDigest: pd.digestAtLastSeal))
        elif (not pd.hadAtLastSeal) and pd.hasNow:
          netDiffs.add(RingDiffItem(key: key, sign: +1, valueDigest: pd.digestNow))
      applyNetDiffsToSolid(checkSolid, netDiffs)
    checkDiskInvariant(
      projectSolidToLiquid(checkSolid).lanes == h.liquidRing.lanes,
      "Two-Gear ring projection mismatch on snapshot reopen for handle " & hid
    )

proc verifyFullDiskContents*(ds: RoCaosDiskStore) =
  ## Deep `caosd doctor`-style full-byte disk audit: reads & verifies every on-disk `RPK1` tag,
  ## every `64-byte` cell in `cells.slab`, every `256-bit` Git object SHA-256 (`blob`, `tree`,
  ## `commit`), every delta chain, and full dependency/ring closure.
  ds.checkNotPoisoned()
  ds.verifySegmentAccounting()
  let st = ds.store
  for oid, meta in ds.packObjectLocs:
    var rpkKind: uint8
    var payload, fullRec: seq[byte]
    checkDiskInvariant(
      ds.preadVerifiedPackRecord(meta.segId, meta.offset, oid, rpkKind, payload, fullRec),
      "Corrupted on-disk RPK1 record for " & oidHex(oid)
    )
    checkDiskInvariant(fullRec.len == meta.recBytes, "RPK1 record byte length mismatch")

  var cellKeys: seq[CanonicalC32]
  for c, orec in st.objects:
    if orec.lifecycle != olcReclaimed:
      cellKeys.add(c)
  for c in cellKeys:
    checkDiskInvariant(st.ensureCanonicalCellsLoaded(c), "Failed to load canonical cells from cells.slab")

  var gitKeys: seq[Digest256]
  for oid, grec in st.gitObjects256:
    if grec.lifecycle != olcReclaimed:
      gitKeys.add(oid)
  for oid in gitKeys:
    let got = st.getGitObject256InMemory(oid, allowTombstoned = true, countTouch = false)
    checkDiskInvariant(got.ok, "Full 256-bit Git SHA-256 verification failed for " & oidHex(oid))

  for _, h in st.handles:
    for _, ent in h.entries:
      let cInfo = inspectCell(ent.cell)
      checkDiskInvariant(
        cInfo.validAlphabet and cInfo.integrityOk and cInfo.c == ent.canonical,
        "Unverified handle cell during full disk audit"
      )

  ds.verifyDiskStoreClosure()

## Read-only integrity scrub of a RoCAOS store (`docs/ONLINE_SCRUB_AND_HOT_BACKUP.md`).
##
## Everything is read with `pread` from descriptors opened `O_RDONLY` (or `dup`ed by a snapshot
## reader); no lock is taken and nothing is ever written. Committed bytes are append-only, so a
## writer may keep committing, rolling, collecting and compacting while a scrub runs: the scrub
## covers the extents that were committed when its `ScrubSource` was taken.

import std/[algorithm, os, posix, sets, strutils, tables]
import ./[rocaos_crypto, rocaos_git_delta, rocaos_cell, rocaos_store, rocaos_disk]

const
  MaxScrubFindings* = 4096
  RidxHeaderBytes = 16 + 256 * 4
  RidxEntryBytes = 32 + 52
  CellWindow = 4096

type
  ScrubFailure* = enum
    sfRecordHeader = "record_header"         ## `RPK1` magic, kind or length
    sfRecordChecksum = "record_checksum"     ## record tag
    sfRecordPayload = "record_payload"       ## tag is right, payload does not decode
    sfObjectHash = "object_hash_mismatch"    ## decoded object does not hash to its id
    sfSlabTruncated = "slab_truncated"
    sfSlabMissing = "slab_missing"
    sfRidxHeader = "ridx_header"             ## offset is in the `.ridx`
    sfRidxChecksum = "ridx_checksum"         ## offset is in the `.ridx`
    sfRidxEntry = "ridx_entry_mismatch"      ## offset of the slab record it describes
    sfCellInvalid = "cell_invalid"           ## `segId` 0: offset is in `cells.slab`
    sfCellGroup = "cell_group"               ## broken multi-cell commit
    sfCellDigest = "cell_digest_mismatch"    ## not the cell the index names
    sfCellsTruncated = "cells_truncated"
    sfWalFrame = "wal_frame"                 ## `segId` is the WAL segment number
    sfSnapshot = "snapshot_checksum"         ## `index.snap`; `segId` 0

  ScrubFinding* = object
    segId*: uint32
    offset*: uint64
    oid*: Digest256 ## Zero when no object is involved
    kind*: ScrubFailure

  ScrubReport* = object
    segmentsChecked*: int
    ridxChecked*: int
    recordsVerified*: int
    cellsVerified*: int
    findings*: seq[ScrubFinding]

  ScrubSegment* = object
    segId*: uint32
    fd*: cint
    extent*: uint64 ## Committed bytes to verify
    sealed*: bool
    ridxFd*: cint ## Pinned `.ridx` of a sealed segment, `-1` when none is held
    ridxPath*: string ## Opened only while the segment is scrubbed, when `ridxFd` is `-1`
    ridxMapped*: RidxFile ## Mapping of a sealed index, read when `ridxPath` was unlinked

  CellRef* = tuple[start, count: uint64] ## Cell indices the index or the WAL points at

  ScrubSource* = object
    dir*: string
    segments*: seq[ScrubSegment] ## Ascending
    cellsFd*: cint
    cellsEnd*: uint64 ## Committed cells
    cellExpect*: Table[uint64, CanonicalC32] ## First cell of a span -> its canonical name
    cellRefs*: seq[CellRef] ## A zero-filled cell is padding only outside all of these

  RecInfo = object
    oid, base: Digest256
    total: int
    kind: uint8
    rawLen: int

proc ok*(r: ScrubReport): bool = r.findings.len == 0

proc add(r: var ScrubReport, kind: ScrubFailure, segId: uint32, offset: uint64,
         oid: Digest256 = default(Digest256)) =
  if r.findings.len >= MaxScrubFindings: return
  for f in r.findings:
    if f.segId == segId and f.offset == offset and f.kind == kind: return
  r.findings.add(ScrubFinding(segId: segId, offset: offset, oid: oid, kind: kind))

proc readAt(fd: cint, offset: uint64, len: int): seq[byte] =
  ## Short only at end of file.
  result = newSeq[byte](len)
  var got = 0
  while got < len:
    let rc = posix.pread(fd, addr result[got], len - got, Off(int64(offset) + int64(got)))
    if rc < 0:
      if errno == EINTR: continue
      raise newException(IOError, "scrub pread failed: " & $strerror(errno))
    if rc == 0: break
    got += rc
  result.setLen(got)

proc fileSize(fd: cint): uint64 =
  var st: Stat
  if posix.fstat(fd, st) != 0:
    raiseOSError(osLastError(), "scrub fstat failed")
  uint64(st.st_size)

proc be(b: openArray[byte], at, n: int): uint64 =
  for i in 0 ..< n: result = (result shl 8) or uint64(b[at + i])

proc digestAt(b: openArray[byte], at: int): Digest256 =
  for i in 0 ..< 32: result[i] = b[at + i]

# ---------------------------------------------------------------------------
# Slab records
# ---------------------------------------------------------------------------

proc recordAt(fd: cint, off, extent: uint64): tuple[framed, intact: bool, info: RecInfo,
                                                    rec: seq[byte]] =
  if off + uint64(PackMinRecordBytes) > extent: return
  let head = readAt(fd, off, PackHeaderBytes)
  if head.len != PackHeaderBytes or head[0] != byte('R') or head[1] != byte('P') or
     head[2] != byte('K') or head[3] != byte('1'):
    return
  let payLen = readPackLen(head, 9)
  let rawLen = readPackLen(head, 5)
  if payLen > MaxSlabPayloadBytes or rawLen > MaxSlabPayloadBytes: return
  let total = PackMinRecordBytes + payLen
  if off + uint64(total) > extent: return
  result.rec = readAt(fd, off, total)
  if result.rec.len != total: return
  result.framed = true
  result.info = RecInfo(oid: digestAt(head, 13), base: digestAt(head, 45), total: total,
                        kind: head[4], rawLen: rawLen)
  var kind: uint8
  var payload: seq[byte]
  result.intact = verifyPackRecordBytes(result.rec, default(Digest256), kind, payload)

proc resync(fd: cint, fromOff, extent: uint64): uint64 =
  ## Offset of the next intact record, or `extent`.
  const Window = 1 shl 20
  var at = fromOff
  while at + uint64(PackMinRecordBytes) <= extent:
    let buf = readAt(fd, at, int(min(uint64(Window + 3), extent - at)))
    if buf.len < 4: break
    for i in 0 .. buf.len - 4:
      if buf[i] == byte('R') and buf[i + 1] == byte('P') and buf[i + 2] == byte('K') and
         buf[i + 3] == byte('1') and recordAt(fd, at + uint64(i), extent).intact:
        return at + uint64(i)
    at += uint64(buf.len - 3)
  extent

type Slabs = object
  fds: Table[uint32, cint]
  intact: Table[tuple[segId: uint32, offset: uint64], RecInfo]
  byOid: Table[Digest256, tuple[segId: uint32, offset: uint64]]
  damaged: HashSet[tuple[segId: uint32, offset: uint64]]
  damagedOids: HashSet[Digest256]

proc openPinned*(path: string): cint =
  ## Read-only descriptor, or `-1` when there is no such file.
  result = posix.open(path.cstring, O_RDONLY or O_CLOEXEC)
  if result < 0 and errno != ENOENT:
    raiseOSError(osLastError(), "scrub cannot open " & path)

proc scrubSegment(src: ScrubSource, seg: ScrubSegment, slabs: var Slabs, rep: var ScrubReport) =
  let size = fileSize(seg.fd)
  let extent = min(seg.extent, size)
  inc rep.segmentsChecked
  slabs.fds[seg.segId] = seg.fd

  var ridx: tuple[present: bool, data: seq[byte]]
  if seg.ridxFd >= 0: ridx = (true, readAt(seg.ridxFd, 0, int(fileSize(seg.ridxFd))))
  elif seg.ridxPath.len > 0:
    # The file by name, so that damage shows up (a truncated mapping would fault instead).
    let fd = openPinned(seg.ridxPath)
    if fd >= 0:
      try: ridx = (true, readAt(fd, 0, int(fileSize(fd))))
      finally: discard posix.close(fd)
    elif seg.ridxMapped != nil: ## compacted away since the source was taken
      ridx = (true, seg.ridxMapped.image)
  # The `.ridx` supplies the id of a record whose own header is damaged.
  var named = initTable[uint64, Digest256]()
  var count = 0
  if ridx.present and ridx.data.len >= RidxHeaderBytes + 32:
    count = int(min(be(ridx.data, 12, 4),
                    uint64((ridx.data.len - RidxHeaderBytes - 32) div RidxEntryBytes)))
    for i in 0 ..< count:
      named[be(ridx.data, RidxHeaderBytes + count * 32 + i * 52, 8)] =
        digestAt(ridx.data, RidxHeaderBytes + i * 32)

  var off = 0'u64
  while off < extent:
    let got = recordAt(seg.fd, off, extent)
    let loc = (seg.segId, off)
    if got.intact:
      slabs.intact[loc] = got.info
      slabs.byOid[got.info.oid] = loc
      inc rep.recordsVerified
      off += uint64(got.info.total)
      continue
    let oid = named.getOrDefault(off, if got.framed: got.info.oid else: default(Digest256))
    rep.add(if got.framed: sfRecordChecksum else: sfRecordHeader, seg.segId, off, oid)
    slabs.damaged.incl(loc)
    slabs.damagedOids.incl(oid)
    let next = off + uint64(got.info.total)
    off =
      if got.framed and (next == extent or next in named or recordAt(seg.fd, next, extent).intact): next
      else: resync(seg.fd, off + 1, extent)
  if size < seg.extent:
    rep.add(sfSlabTruncated, seg.segId, size)

  if not ridx.present: return ## rebuilt at the next open; holds nothing of its own
  inc rep.ridxChecked
  template d: untyped = ridx.data
  if d.len < RidxHeaderBytes + 32:
    rep.add(sfRidxHeader, seg.segId, uint64(d.len))
    return
  for (at, want) in [(0, 0x52525831'u64), (4, 1'u64), (8, uint64(seg.segId))]:
    if be(d, at, 4) != want:
      rep.add(sfRidxHeader, seg.segId, uint64(at))
      return
  count = int(be(d, 12, 4))
  if uint64(d.len) != uint64(RidxHeaderBytes + 32) + be(d, 12, 4) * uint64(RidxEntryBytes):
    rep.add(sfRidxHeader, seg.segId, 12)
    return
  let body = d.len - 32
  let sealedOk = sha256Digest(d.toOpenArray(0, body - 1)) == digestAt(d, body)
  var attributed = false
  var fanout: array[256, int]
  for i in 0 ..< count:
    let key = digestAt(d, RidxHeaderBytes + i * 32)
    inc fanout[int(key[0])]
    let at = RidxHeaderBytes + count * 32 + i * 52
    let offset = be(d, at, 8)
    let loc = (seg.segId, offset)
    if loc in slabs.damaged: continue
    if loc in slabs.intact and slabs.intact[loc].oid == key:
      let r = slabs.intact[loc]
      if be(d, at + 8, 4) != uint64(r.total) or be(d, at + 12, 4) != uint64(r.rawLen) or
         d[at + 16] != r.kind or digestAt(d, at + 20) != r.base or
         d[at + 17] != 0 or d[at + 18] != 0 or d[at + 19] != 0:
        rep.add(sfRidxEntry, seg.segId, offset, r.oid)
        attributed = true
    else:
      # Either the key or the offset is wrong: name the record the entry meant.
      var trueOff = offset
      var oid = key
      if key in slabs.byOid and slabs.byOid[key].segId == seg.segId:
        trueOff = slabs.byOid[key].offset
      elif loc in slabs.intact:
        oid = slabs.intact[loc].oid
      elif size < seg.extent:
        continue ## already reported as truncation
      rep.add(sfRidxEntry, seg.segId, trueOff, oid)
      attributed = true
  if not sealedOk and not attributed:
    var total = 0
    for b in 0 .. 255:
      total += fanout[b]
      if be(d, 16 + 4 * b, 4) != uint64(total):
        rep.add(sfRidxChecksum, seg.segId, uint64(16 + 4 * b))
        return
    rep.add(sfRidxChecksum, seg.segId, uint64(body))

type Resolved = enum
  rOk, rUnavailable, rBad

proc resolve(slabs: var Slabs, loc: tuple[segId: uint32, offset: uint64],
             cache: var Table[Digest256, seq[byte]], body: var seq[byte],
             depth: int): Resolved =
  ## Content of an intact record. `rUnavailable`: a base is damaged (reported already) or not
  ## in any slab (a cell-backed or collected base); the record tag has still been verified.
  if depth > MaxGitDeltaChainDepth: return rUnavailable
  let info = slabs.intact[loc]
  if info.oid in cache:
    body = cache[info.oid]
    return rOk
  let rec = readAt(slabs.fds[loc.segId], loc.offset, info.total)
  if rec.len != info.total: return rUnavailable
  var decoded: seq[byte]
  if not decodePackPayload(info.kind, info.rawLen,
                           rec[PackHeaderBytes ..< rec.len - RecordTagBytes], decoded):
    return rBad
  if not isDeltaKind(info.kind):
    body = decoded
  else:
    if info.base in slabs.damagedOids or info.base notin slabs.byOid: return rUnavailable
    var base: seq[byte]
    if slabs.resolve(slabs.byOid[info.base], cache, base, depth + 1) != rOk:
      return rUnavailable
    if not applyGitDelta(base, decoded, body, MaxSlabPayloadBytes): return rBad
  if body.len != info.rawLen: return rBad
  if depth > 0:
    if cache.len >= 32: cache.clear()
    cache[info.oid] = body
  rOk

proc verifyObjects(slabs: var Slabs, rep: var ScrubReport) =
  var cache = initTable[Digest256, seq[byte]]()
  for loc, info in slabs.intact:
    var body: seq[byte]
    case slabs.resolve(loc, cache, body, 0)
    of rUnavailable: discard
    of rBad: rep.add(sfRecordPayload, loc.segId, loc.offset, info.oid)
    of rOk:
      let tag =
        case fullKindOf(info.kind)
        of PackKindFullGitTree, PackKindSha1Tree: "tree"
        of PackKindFullGitCommit, PackKindSha1Commit: "commit"
        else: "blob"
      if gitObjectKey(tag, body, isSha1Key(info.oid)).digest != info.oid:
        rep.add(sfObjectHash, loc.segId, loc.offset, info.oid)

# ---------------------------------------------------------------------------
# `cells.slab`
# ---------------------------------------------------------------------------

type CellFile = object
  fd: cint
  start, count: uint64
  buf: seq[byte]

proc cell(c: var CellFile, i: uint64): RoCaosCell =
  if i < c.start or i >= c.start + uint64(c.buf.len div CellBytes):
    c.start = i
    c.buf = readAt(c.fd, i * uint64(CellBytes),
                   int(min(uint64(CellWindow), c.count - i)) * CellBytes)
  let at = int(i - c.start) * CellBytes
  if at + CellBytes <= c.buf.len:
    for j in 0 ..< CellBytes: result[j] = char(c.buf[at + j])

proc badCellOfGroup(group: openArray[RoCaosCell]): int =
  ## The first continuation cell that breaks the ring link; `0` blames the head.
  var link = 0x4341'u16
  for slot in 0 ..< group.len - 1:
    var got: int
    var chunk: array[48, byte]
    var field: uint16
    if not unpackDataContinuationCell(group[slot + 1], got, chunk, field) or got != slot:
      return slot + 1
    link = stepDataCellRingLink(link, slot, chunk)
    if slot < group.len - 2:
      if field != link: return slot + 1
    elif (field and 0x03FF'u16) != (link and 0x03FF'u16):
      return slot + 1
  0

proc scrubCells(src: ScrubSource, rep: var ScrubReport) =
  if src.cellsEnd == 0: return
  let onDisk = fileSize(src.cellsFd) div uint64(CellBytes)
  var cells = CellFile(fd: src.cellsFd, count: min(src.cellsEnd, onDisk))
  if onDisk < src.cellsEnd:
    rep.add(sfCellsTruncated, 0, onDisk * uint64(CellBytes))
  var referenced = newSeq[uint64](int((cells.count + 63) div 64)) ## One bit per cell
  for (start, count) in src.cellRefs:
    if start >= cells.count: continue
    for k in start ..< start + min(count, cells.count - start):
      referenced[int(k shr 6)] = referenced[int(k shr 6)] or (1'u64 shl (k and 63))
  var i = 0'u64
  while i < cells.count:
    let head = cells.cell(i)
    let at = i * uint64(CellBytes)
    inc i
    if isZeroPadCell(head):
      # Padding or a block dropped by compaction, unless something still points here.
      let k = i - 1
      if (referenced[int(k shr 6)] and (1'u64 shl (k and 63))) != 0:
        rep.add(sfCellInvalid, 0, at)
      continue
    let info = inspectCell(head)
    if not info.validAlphabet or not info.integrityOk:
      rep.add(sfCellInvalid, 0, at)
      continue
    inc rep.cellsVerified
    if i - 1 in src.cellExpect and canonicalC(head) != src.cellExpect[i - 1]:
      rep.add(sfCellDigest, 0, at)
    if info.kind != ckHeadPointer or info.trailingDataCells == 0: continue
    let m = uint64(info.trailingDataCells)
    if i + m > cells.count:
      rep.add(sfCellGroup, 0, at)
      continue
    var group = @[head]
    var holed = false
    for k in 0'u64 ..< m:
      group.add(cells.cell(i + k))
      holed = holed or isZeroPadCell(group[^1])
    if holed: continue ## a dead span partly dropped by compaction, or reported cell by cell
    let scan = scanAndUnpackCells(group)
    if scan.commits.len != 1 or not scan.commits[0].commitVerified or
       scan.commits[0].rawCells.len != group.len:
      rep.add(sfCellGroup, 0, at + uint64(badCellOfGroup(group) * CellBytes))

proc runScrub*(src: ScrubSource, rep: var ScrubReport) =
  var slabs: Slabs
  for seg in src.segments:
    src.scrubSegment(seg, slabs, rep)
  slabs.verifyObjects(rep)
  src.scrubCells(rep)

# ---------------------------------------------------------------------------
# A source taken from the files alone, next to a live or crashed writer
# ---------------------------------------------------------------------------

type
  SnapMarks = object
    present, sound: bool
    walSeg: int       ## The snapshot covers the WAL up to `(walSeg, walOffset)`
    walOffset: uint64
    activeSeg: uint32
    cellsEnd: uint64

  WalRef = tuple[wal: int, at: uint64, span: CellRef] ## Cells named by the frame at `(wal, at)`

proc openSnapshotAndCells(dir: string): tuple[snapFd, cellsFd: cint] =
  ## A pair that belongs together. The writer replaces `cells.slab` only after `index.snap`, so
  ## if the snapshot's name still leads to the file opened before `cells.slab` was, the cells
  ## have not been compacted past what that snapshot keeps.
  let snap = dir / "index.snap"
  for attempt in 0 ..< 1000:
    result.snapFd = openPinned(snap)
    result.cellsFd = openPinned(dir / "cells.slab")
    var held, named: Stat
    let exists = posix.stat(snap.cstring, named) == 0
    if result.snapFd < 0:
      if not exists: return
    elif exists and posix.fstat(result.snapFd, held) == 0 and held.st_dev == named.st_dev and
         held.st_ino == named.st_ino:
      return
    if result.snapFd >= 0: discard posix.close(result.snapFd)
    if result.cellsFd >= 0: discard posix.close(result.cellsFd)
    sleep(1)
  raise newException(IOError, "scrub: index.snap is replaced faster than it can be opened: " & dir)

proc scrubSnapshot(fd: cint, expect: var Table[uint64, CanonicalC32], refs: var seq[CellRef],
                   sealedBytes: var Table[uint32, uint64],
                   rep: var ScrubReport): SnapMarks =
  ## Checks the `index.snap` trailer and takes its watermarks, sealed lengths and cell spans
  ## (layout: `rocaos_disk_snapshot.nim`). It is replaced atomically, never edited.
  if fd < 0: return
  result.present = true
  let b = readAt(fd, 0, int(fileSize(fd)))
  let body = b.len - RecordTagBytes
  var sound = b.len >= 64 and b[0] == byte('R') and b[1] == byte('I') and b[2] == byte('S') and
              b[3] == byte('1')
  if sound:
    let sum = sha256Digest(b.toOpenArray(0, body - 1))
    for i in 0 ..< RecordTagBytes:
      sound = sound and b[body + i] == sum[i]
  if not sound:
    rep.add(sfSnapshot, 0, uint64(max(0, body)))
    return
  var pos = 4
  template take(n: int): uint64 =
    if pos + n > body: return
    pos += n
    be(b, pos - n, n)
  template skip(n: int) =
    if n < 0 or pos + n > body: return
    pos += n
  result.sound = true
  let version = take(4)
  result.walOffset = take(8)
  result.cellsEnd = take(8)
  skip(8)
  result.activeSeg = uint32(take(4))
  skip(4 + 16)
  if version >= 6: result.walSeg = int(take(4))
  if version >= 7: skip(4)
  skip(1 + 4 + 4 + 18 * 8)
  let segments = take(4)
  for _ in 0'u64 ..< segments:
    let id = uint32(take(4))
    let committed = take(8)
    let flags = take(1)
    skip(4 + 8)
    if (flags and 3) == 1: ## sealed, not unlinked
      sealedBytes[id] = max(sealedBytes.getOrDefault(id), committed)
  let objects = take(4)
  for _ in 0'u64 ..< objects:
    if pos + 32 > body: return
    var c: CanonicalC32
    for i in 0 ..< 32: c[i] = b[pos + i]
    skip(32)
    let lifecycle = take(1)
    skip(3 * 4 + 32)
    if take(1) != 0:
      let start = take(8)
      let count = take(2)
      if take(1) != 0: skip(32)
      if lifecycle != uint64(ord(olcReclaimed)):
        expect[start] = c
        refs.add((start, count))
    else:
      let raw = take(2)
      skip(int(raw) * CellBytes)
      let invariant = take(4)
      skip(int(invariant))

proc frameLen(b: openArray[byte], at: int): int =
  ## Length of the tag-valid `RWL1` frame at `at`, or `0`.
  if at + WalMinRecordBytes > b.len or b[at] != byte('R') or b[at + 1] != byte('W') or
     b[at + 2] != byte('L') or b[at + 3] != byte('1'):
    return 0
  let bodyLen = be(b, at + 4, 4)
  if bodyLen < uint64(WalMinRecordBytes - WalHeaderBytes - RecordTagBytes) or
     bodyLen > uint64(b.len - at - WalHeaderBytes - RecordTagBytes):
    return 0
  let tagAt = at + WalHeaderBytes + int(bodyLen)
  let sum = sha256Digest(b.toOpenArray(at, tagAt - 1))
  for i in 0 ..< RecordTagBytes:
    if b[tagAt + i] != sum[i]: return 0
  WalHeaderBytes + int(bodyLen) + RecordTagBytes

proc walSeq(name: string): int =
  ## `handles.<seq>.wal`, the legacy `handles.wal` as `0`, else `-1`.
  if name == "handles.wal": return 0
  if name.len < 13 or not name.startsWith("handles.") or not name.endsWith(".wal"): return -1
  try: parseInt(name[8 ..< name.len - 4])
  except ValueError: -1

proc walCellRefs(b: openArray[byte], at, len, wal: int, refs: var seq[WalRef]) =
  ## Cells a `walPutEntry` or `walSealHandle` frame will read at replay
  ## (layouts: `rocaos_disk.nim`).
  let op = b[at + WalHeaderBytes]
  var pos = at + WalHeaderBytes + 24 # past the common body header
  let stop = at + len - RecordTagBytes
  template take(n: int): uint64 =
    if pos + n > stop: return
    pos += n
    be(b, pos - n, n)
  template skip(n: int) =
    let by = n ## `n` may read, so evaluate it once
    if pos + by > stop: return
    pos += by
  template name(start, count: uint64) =
    refs.add((wal, uint64(at), (start, count)))
  if op == uint8(ord(walPutEntry)):
    let sub = take(1)
    if sub > 1: return ## a curry mount has no cells
    for _ in 0 ..< 2: skip(int(take(2))) # handle id, path
    if sub == 0:
      let start = take(8)
      let count = take(2)
      skip(8)
      let flags = take(1)
      name(start, count + uint64(ord((flags and 0x10) != 0))) # and the conflict cell
    else:
      skip(4 + 8)
      name(take(8), 1'u64)
  elif op == uint8(ord(walSealHandle)):
    skip(int(take(2)))
    name(take(8), 1'u64)

proc walWatermarks(dir: string, activeSeg: var uint32, packEnd, cellsEnd: var uint64,
                   sealedBytes: var Table[uint32, uint64], refs: var seq[WalRef],
                   pruned: var bool, rep: var ScrubReport): int =
  ## Highest extents any intact frame commits, and the cells the frames name; returns the
  ## number of WAL files read.
  var names: seq[tuple[seq: int, path: string]]
  for kind, path in walkDir(dir):
    let n = walSeq(extractFilename(path))
    if kind == pcFile and n >= 0: names.add((n, path))
  var newest = 0
  var oldest = high(int)
  for (n, _) in names:
    newest = max(newest, n)
    oldest = min(oldest, n)
  for (n, path) in names:
    let fd = posix.open(path.cstring, O_RDONLY)
    if fd < 0: continue ## pruned behind a snapshot
    var b: seq[byte]
    try:
      b = readAt(fd, 0, int(fileSize(fd)))
    finally:
      discard posix.close(fd)
    inc result
    var at = 0
    while at < b.len:
      let len = frameLen(b, at)
      if len == 0:
        # Damage if a valid frame follows, or in any file but the newest (a WAL file is
        # complete and durable before its successor exists). Otherwise a tail that is still
        # being written.
        var next = at + 1
        while next + WalMinRecordBytes <= b.len and frameLen(b, next) == 0: inc next
        if next + WalMinRecordBytes > b.len:
          if n < newest: rep.add(sfWalFrame, uint32(n), uint64(at))
          break
        rep.add(sfWalFrame, uint32(n), uint64(at))
        at = next
        continue
      let bodyAt = at + WalHeaderBytes
      if b[bodyAt] == uint8(ord(walSegmentHeader)):
        if at == 0 and n == oldest: pruned = true ## it names a predecessor that is gone
        at += len ## written around a rollover: its watermarks commit nothing
        continue
      walCellRefs(b, at, len, n, refs)
      let seg = uint32(be(b, bodyAt + 4, 4))
      let pack = be(b, bodyAt + 8, 8)
      cellsEnd = max(cellsEnd, be(b, bodyAt + 16, 8))
      if seg > activeSeg:
        activeSeg = seg
        packEnd = pack
      elif seg == activeSeg:
        packEnd = max(packEnd, pack)
      if b[bodyAt] == uint8(ord(walRollPackSegment)) and
         len == WalHeaderBytes + 24 + 16 + RecordTagBytes:
        sealedBytes[uint32(be(b, bodyAt + 24, 4))] = be(b, bodyAt + 28, 8)
      at += len

proc scrubDir*(dir: string): ScrubReport =
  ## Verifies the committed bytes of the store in `dir` without opening it: no lock, no
  ## recovery, no writes. Safe next to a running writer.
  if not dirExists(dir):
    raise newException(IOError, "not a RoCAOS store: " & dir)
  var src = ScrubSource(dir: dir, cellsFd: -1)
  var activeSeg = 0'u32
  var packEnd, cellsEnd = 0'u64
  var sealedBytes: Table[uint32, uint64]
  var wals = 0
  var pruned = false
  var walRefs: seq[WalRef]
  for attempt in 0 ..< 100: ## a rollover can hide every WAL file from one listing
    wals = walWatermarks(dir, activeSeg, packEnd, cellsEnd, sealedBytes, walRefs, pruned, result)
    if wals > 0: break
    sleep(1)
  if wals == 0:
    raise newException(IOError, "not a RoCAOS store (no handles.*.wal): " & dir)
  let (snapFd, cellsFd) = openSnapshotAndCells(dir)
  var snap: SnapMarks
  try:
    snap = scrubSnapshot(snapFd, src.cellExpect, src.cellRefs, sealedBytes, result)
  except CatchableError:
    if cellsFd >= 0: discard posix.close(cellsFd)
    raise
  finally:
    if snapFd >= 0: discard posix.close(snapFd)
  cellsEnd = max(cellsEnd, snap.cellsEnd)
  if snap.activeSeg > activeSeg:
    activeSeg = snap.activeSeg
    packEnd = 0
  # Frames the snapshot covers may name cells that compaction has dropped since. With a damaged
  # snapshot its position is unknown, and compaction is ruled out only for a whole WAL history.
  if not snap.present or snap.sound or not pruned:
    for r in walRefs:
      if not snap.sound or r.wal > snap.walSeg or (r.wal == snap.walSeg and r.at >= snap.walOffset):
        src.cellRefs.add(r.span)
  src.cellsFd = cellsFd

  var ids: seq[uint32]
  var indexed: seq[uint32]
  for kind, path in walkDir(dir):
    let name = extractFilename(path)
    if kind != pcFile: continue
    var id: uint32
    if parsePackSegmentIdFromFileName(name, id):
      ids.add(id)
    elif name.startsWith(RidxPrefix) and name.endsWith(".ridx"):
      try: indexed.add(uint32(parseUInt(name[RidxPrefix.len ..< name.len - 5])))
      except ValueError: discard
  ids.sort()
  try:
    for id in ids:
      if id > activeSeg: continue ## not committed yet
      let fd = posix.open(packSegmentPath(dir, id).cstring, O_RDONLY)
      if fd < 0:
        if errno == ENOENT: continue ## reclaimed since the listing
        raiseOSError(osLastError(), "scrub cannot open " & packSegmentPath(dir, id))
      let extent =
        if id == activeSeg: packEnd
        else: max(fileSize(fd), sealedBytes.getOrDefault(id))
      src.segments.add(ScrubSegment(segId: id, fd: fd, extent: extent, sealed: id < activeSeg,
                                    ridxFd: -1))
      if id < activeSeg: src.segments[^1].ridxFd = openPinned(ridxPath(dir, id))
    # The `.ridx` is removed before its slab, so one without a slab is damage.
    for id in indexed:
      if not fileExists(packSegmentPath(dir, id)) and fileExists(ridxPath(dir, id)):
        result.add(sfSlabMissing, id, 0)
    if cellsEnd > 0:
      if src.cellsFd < 0:
        result.add(sfCellsTruncated, 0, 0)
      else:
        src.cellsEnd = cellsEnd
    runScrub(src, result)
  finally:
    for seg in src.segments:
      discard posix.close(seg.fd)
      if seg.ridxFd >= 0: discard posix.close(seg.ridxFd)
    if src.cellsFd >= 0: discard posix.close(src.cellsFd)

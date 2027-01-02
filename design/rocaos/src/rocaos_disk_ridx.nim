## Immutable 256-fanout index of one sealed `pack_delta.<seg>.slab`, mapped read-only.
## Big-endian layout (`docs/MMAP_RIDX_INDEX.md`):
##   "RRX1" | u32 version | u32 segId | u32 count | 256 x u32 cumulative fanout |
##   count x 32B key (sorted) | count x record | 32B SHA-256 of everything before it
## record: u64 offset | u32 storedLen | u32 rawLen | u8 kind | 3B zero | 32B baseKey
##
## A `.ridx` holds no information that is not in the writer's index: a missing or damaged one is
## rebuilt, never trusted.

import std/[algorithm, memfiles, os, posix, strutils, tables]
import ./rocaos_crypto

const
  RidxMagic = "RRX1"
  RidxVersion = 1'u32
  FanoutAt = 16
  KeysAt = FanoutAt + 256 * 4
  KeyBytes = 32
  RecBytes = 52
  TrailerBytes = 32
  RidxTmpSuffix* = ".ridx.tmp"
  RidxPrefix* = "pack_delta_"
    ## Not `pack_delta.`: every file of that prefix in the store is a slab.

type
  RidxEntry* = object
    key*: Digest256
    offset*: uint64
    storedLen*: uint32
    rawLen*: uint32
    kind*: uint8
    baseKey*: Digest256

  RidxFileObj = object
    map: MemFile
    image: seq[byte] ## Instead of `map`, for an index built in memory and not written
    data: ptr UncheckedArray[byte]
    size: int
    count: int
    sum: uint64

  RidxFile* = ref RidxFileObj ## Unmapped when the last writer or reader drops it

proc `=destroy`(f: RidxFileObj) =
  if f.map.mem != nil:
    discard munmap(f.map.mem, f.map.size)

func ridxFileName*(segId: uint32): string =
  RidxPrefix & align($segId, 6, '0') & ".ridx"

func ridxPath*(dir: string, segId: uint32): string =
  dir / ridxFileName(segId)

func len*(f: RidxFile): int = f.count

proc image*(f: RidxFile): seq[byte] =
  ## A copy of the whole mapped file. The mapping outlives an unlink, so no descriptor is needed.
  result = newSeq[byte](f.size)
  if f.size > 0:
    copyMem(addr result[0], f.data, f.size)

proc bytes(f: RidxFile): ptr UncheckedArray[byte] {.inline.} =
  f.data

proc beAt(f: RidxFile, at, n: int): uint64 {.inline.} =
  for i in 0 ..< n:
    result = (result shl 8) or uint64(f.bytes[at + i])

proc digestAt(f: RidxFile, at: int): Digest256 {.inline.} =
  copyMem(addr result[0], addr f.bytes[at], KeyBytes)

proc fanout(f: RidxFile, b: int): int {.inline.} =
  int(f.beAt(FanoutAt + 4 * b, 4))

proc entry*(f: RidxFile, i: int): RidxEntry =
  doAssert i >= 0 and i < f.count
  let at = KeysAt + f.count * KeyBytes + i * RecBytes
  RidxEntry(key: f.digestAt(KeysAt + i * KeyBytes), offset: f.beAt(at, 8),
            storedLen: uint32(f.beAt(at + 8, 4)), rawLen: uint32(f.beAt(at + 12, 4)),
            kind: f.bytes[at + 16], baseKey: f.digestAt(at + 20))

proc find*(f: RidxFile, key: Digest256): int =
  ## Index of `key`, or `-1`.
  var lo = if key[0] == 0: 0 else: f.fanout(int(key[0]) - 1)
  var hi = f.fanout(int(key[0]))
  while lo < hi:
    let mid = (lo + hi) shr 1
    let c = cmpMem(addr f.bytes[KeysAt + mid * KeyBytes], unsafeAddr key[0], KeyBytes)
    if c == 0: return mid
    if c < 0: lo = mid + 1
    else: hi = mid
  -1

proc key*(f: RidxFile, i: int): Digest256 =
  doAssert i >= 0 and i < f.count
  f.digestAt(KeysAt + i * KeyBytes)

func checksum*(f: RidxFile): uint64 = f.sum
  ## Fast checksum of the whole image. `index.snap` records it, under its own SHA-256.

proc fastSum(data: ptr UncheckedArray[byte], len: int): uint64 =
  ## Four lanes of bijective steps: a change of any one word changes the result.
  var h = [0x9E3779B97F4A7C15'u64, 0xC2B2AE3D27D4EB4F'u64,
           0x165667B19E3779F9'u64, 0x27D4EB2F165667C5'u64]
  var at = 0
  while at + 32 <= len:
    var w: array[4, uint64]
    copyMem(addr w, addr data[at], 32)
    for k in 0 .. 3:
      h[k] = (h[k] xor w[k]) * 0x9FB21C651E98DF25'u64
      h[k] = h[k] xor (h[k] shr 29)
    at += 32
  while at < len:
    h[0] = (h[0] xor uint64(data[at])) * 0x100000001B3'u64
    inc at
  result = uint64(len)
  for k in 0 .. 3:
    result = (result xor h[k]) * 0x9FB21C651E98DF25'u64

proc validRidx(f: RidxFile, segId: uint32, checked: bool, want: uint64): bool =
  ## Sets `count` and `sum`. `checked`: compare `want` instead of the SHA-256 trailer.
  if f.size < KeysAt + TrailerBytes:
    return false
  for i in 0 ..< 4:
    if char(f.bytes[i]) != RidxMagic[i]: return false
  if f.beAt(4, 4) != uint64(RidxVersion) or f.beAt(8, 4) != uint64(segId):
    return false
  let count = int(f.beAt(12, 4))
  let body = f.size - TrailerBytes
  if int64(KeysAt) + int64(count) * (KeyBytes + RecBytes) != int64(body):
    return false
  f.sum = fastSum(f.data, f.size)
  if checked:
    if f.sum != want: return false
  elif sha256Digest(f.bytes.toOpenArray(0, body - 1)) != f.digestAt(body):
    return false
  f.count = count
  # Structure, so that a lookup can never leave the arrays.
  var prev = 0
  for b in 0 .. 255:
    let n = f.fanout(b)
    if n < prev or n > count: return false
    for i in prev ..< n:
      if int(f.bytes[KeysAt + i * KeyBytes]) != b: return false
      if i > prev and cmpMem(addr f.bytes[KeysAt + (i - 1) * KeyBytes],
                             addr f.bytes[KeysAt + i * KeyBytes], KeyBytes) >= 0:
        return false
    prev = n
  if prev != count:
    return false
  true

proc openRidxImpl(path: string, segId: uint32, checked: bool, want: uint64): RidxFile =
  var map: MemFile
  try:
    map = memfiles.open(path, fmRead)
  except OSError:
    return nil
  let f = RidxFile(map: map, data: cast[ptr UncheckedArray[byte]](map.mem), size: map.size)
  if not validRidx(f, segId, checked, want):
    return nil
  f

proc openRidx*(path: string, segId: uint32): RidxFile =
  ## `nil` when the file is absent, truncated, damaged or belongs to another segment.
  openRidxImpl(path, segId, false, 0)

proc openRidxChecked*(path: string, segId: uint32, want: uint64): RidxFile =
  ## As `openRidx`, proving the bytes by the checksum an authenticated `index.snap` recorded.
  openRidxImpl(path, segId, true, want)

func encodeRidx(segId: uint32, entries: openArray[RidxEntry]): seq[byte] =
  ## `entries` must be sorted by key, without duplicates.
  result = newSeqOfCap[byte](KeysAt + entries.len * (KeyBytes + RecBytes) + TrailerBytes)
  template put(v: uint64, n: int) =
    for i in countdown(n - 1, 0):
      result.add(byte((v shr (8 * i)) and 0xFF'u64))
  for c in RidxMagic: result.add(byte(c))
  put(uint64(RidxVersion), 4)
  put(uint64(segId), 4)
  put(uint64(entries.len), 4)
  var counts: array[256, int]
  for e in entries: inc counts[int(e.key[0])]
  var total = 0
  for n in counts:
    total += n
    put(uint64(total), 4)
  for e in entries: result.add(e.key)
  for e in entries:
    put(e.offset, 8)
    put(uint64(e.storedLen), 4)
    put(uint64(e.rawLen), 4)
    result.add(e.kind)
    for _ in 0 ..< 3: result.add(0'u8)
    result.add(e.baseKey)
  let digest = sha256Digest(result)
  result.add(digest)

proc c_rename(oldname, newname: cstring): cint {.importc: "rename", header: "<stdio.h>".}

proc sortEntries(entries: var seq[RidxEntry]) =
  entries.sort(proc(a, b: RidxEntry): int =
    cmpMem(unsafeAddr a.key[0], unsafeAddr b.key[0], KeyBytes))

proc memoryRidx*(segId: uint32, entries: var seq[RidxEntry]): RidxFile =
  sortEntries(entries)
  let f = RidxFile(image: encodeRidx(segId, entries))
  f.data = cast[ptr UncheckedArray[byte]](addr f.image[0])
  f.size = f.image.len
  if validRidx(f, segId, false, 0): f else: nil

proc writeRidx*(dir: string, segId: uint32, entries: var seq[RidxEntry]) =
  ## Atomic: temporary file, `fsync`, `rename`, directory `fsync`.
  sortEntries(entries)
  let img = encodeRidx(segId, entries)
  let path = ridxPath(dir, segId)
  let tmp = dir / (RidxPrefix & align($segId, 6, '0') & RidxTmpSuffix)
  let fd = posix.open(tmp.cstring, O_WRONLY or O_CREAT or O_TRUNC, 0o644)
  if fd < 0:
    raiseOSError(osLastError(), "Failed to create " & tmp)
  try:
    var done = 0
    while done < img.len:
      let rc = posix.write(fd, unsafeAddr img[done], img.len - done)
      if rc < 0 and errno == EINTR: continue
      if rc <= 0: raiseOSError(osLastError(), "Failed to write " & tmp)
      done += rc
    if posix.fsync(fd) != 0:
      raiseOSError(osLastError(), "fsync failed on " & tmp)
  except CatchableError:
    discard posix.close(fd)
    discard posix.unlink(tmp.cstring)
    raise
  discard posix.close(fd)
  if c_rename(tmp.cstring, path.cstring) != 0:
    let err = osLastError()
    discard posix.unlink(tmp.cstring)
    raiseOSError(err, "Atomic rename to " & path & " failed")
  let dfd = posix.open(dir.cstring, O_RDONLY)
  if dfd >= 0:
    discard posix.fsync(dfd)
    discard posix.close(dfd)

# ---------------------------------------------------------------------------
# Lifecycle state of a mapped segment: 2 bits per entry, immutable once shared
# ---------------------------------------------------------------------------

const
  RidxStale* = 0'u8      ## Not the record of its key (superseded or rolled back)
  RidxRecordOnly* = 1'u8 ## A retained delta base that is no longer an object
  RidxLive* = 2'u8
  RidxTombstoned* = 3'u8

type SealedSegment* = ref object
  segId*: uint32
  file*: RidxFile
  states: seq[uint8]

proc newSealedSegment*(segId: uint32, file: RidxFile,
                       stateOf: proc(e: RidxEntry): uint8): SealedSegment =
  result = SealedSegment(segId: segId, file: file, states: newSeq[uint8]((file.len + 3) div 4))
  for i in 0 ..< file.len:
    result.states[i shr 2] = result.states[i shr 2] or (stateOf(file.entry(i)) shl (2 * (i and 3)))

proc newSealedSegment*(segId: uint32, file: RidxFile, states: sink seq[uint8]): SealedSegment =
  ## `states`: 2 bits per entry, as `state` reads them.
  doAssert states.len == (file.len + 3) div 4
  SealedSegment(segId: segId, file: file, states: states)

proc state*(s: SealedSegment, i: int): uint8 {.inline.} =
  (s.states[i shr 2] shr (2 * (i and 3))) and 3'u8

# ---------------------------------------------------------------------------
# The index of a sealed slab is a function of its record headers
# ---------------------------------------------------------------------------

proc slabEntries*(path: string, committed: uint64,
                  outEntries: var seq[RidxEntry]): bool =
  ## One entry per id in the `RPK1` records of the first `committed` bytes; the last one wins.
  ## `false` when the headers cannot be walked. Payloads are checked when they are read.
  const Header = 77   # "RPK1" | kind | u32 rawLen | u32 payloadLen | oid | baseOid
  const Tag = 16
  outEntries = @[]
  if committed == 0'u64: return true
  var map: MemFile
  try:
    map = memfiles.open(path, fmRead)
  except OSError:
    return false
  defer: map.close()
  if uint64(map.size) < committed: return false
  let data = cast[ptr UncheckedArray[byte]](map.mem)
  proc be32(at: int): uint32 =
    for k in 0 .. 3: result = (result shl 8) or uint32(data[at + k])
  var at = 0
  var seen = initTable[Digest256, int]()
  while uint64(at) < committed:
    if uint64(at) + uint64(Header + Tag) > committed or data[at] != byte('R') or
       data[at + 1] != byte('P') or data[at + 2] != byte('K') or data[at + 3] != byte('1'):
      return false
    var e = RidxEntry(offset: uint64(at), kind: data[at + 4], rawLen: be32(at + 5))
    let total = uint64(be32(at + 9)) + uint64(Header + Tag)
    if uint64(at) + total > committed: return false
    e.storedLen = uint32(total)
    copyMem(addr e.key[0], addr data[at + 13], KeyBytes)
    if e.kind == 1'u8 or (e.kind and 0x20'u8) != 0'u8: ## `REF_DELTA` or delta flag
      copyMem(addr e.baseKey[0], addr data[at + 45], KeyBytes)
    seen.withValue(e.key, i):
      outEntries[i[]] = e
    do:
      seen[e.key] = outEntries.len
      outEntries.add(e)
    at += int(total)
  true

proc ridxFromSlab*(path: string, segId: uint32, committed: uint64): RidxFile =
  var entries: seq[RidxEntry]
  if slabEntries(path, committed, entries): memoryRidx(segId, entries) else: nil

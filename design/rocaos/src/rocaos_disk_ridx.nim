## Immutable 256-fanout index of one sealed `pack_delta.<seg>.slab`, mapped read-only.
## Big-endian layout (`docs/MMAP_RIDX_INDEX.md`):
##   "RRX1" | u32 version | u32 segId | u32 count | 256 x u32 cumulative fanout |
##   count x 32B key (sorted) | count x record | 32B SHA-256 of everything before it
## record: u64 offset | u32 storedLen | u32 rawLen | u8 kind | 3B zero | 32B baseKey
##
## A `.ridx` holds no information that is not in the writer's index: a missing or damaged one is
## rebuilt, never trusted.

import std/[algorithm, memfiles, os, posix, strutils]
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
    count: int

  RidxFile* = ref RidxFileObj ## Unmapped when the last writer or reader drops it

proc `=destroy`(f: RidxFileObj) =
  if f.map.mem != nil:
    discard munmap(f.map.mem, f.map.size)

func ridxFileName*(segId: uint32): string =
  RidxPrefix & align($segId, 6, '0') & ".ridx"

func ridxPath*(dir: string, segId: uint32): string =
  dir / ridxFileName(segId)

func len*(f: RidxFile): int = f.count

proc bytes(f: RidxFile): ptr UncheckedArray[byte] {.inline.} =
  cast[ptr UncheckedArray[byte]](f.map.mem)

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

proc openRidx*(path: string, segId: uint32): RidxFile =
  ## `nil` when the file is absent, truncated, damaged or belongs to another segment.
  var map: MemFile
  try:
    map = memfiles.open(path, fmRead)
  except OSError:
    return nil
  let f = RidxFile(map: map)
  if map.size < KeysAt + TrailerBytes:
    return nil
  for i in 0 ..< 4:
    if char(f.bytes[i]) != RidxMagic[i]: return nil
  if f.beAt(4, 4) != uint64(RidxVersion) or f.beAt(8, 4) != uint64(segId):
    return nil
  let count = int(f.beAt(12, 4))
  let body = map.size - TrailerBytes
  if int64(KeysAt) + int64(count) * (KeyBytes + RecBytes) != int64(body):
    return nil
  if sha256Digest(f.bytes.toOpenArray(0, body - 1)) != f.digestAt(body):
    return nil
  f.count = count
  # Structure, so that a lookup can never leave the arrays.
  var prev = 0
  for b in 0 .. 255:
    let n = f.fanout(b)
    if n < prev or n > count: return nil
    for i in prev ..< n:
      if int(f.bytes[KeysAt + i * KeyBytes]) != b: return nil
      if i > prev and cmpMem(addr f.bytes[KeysAt + (i - 1) * KeyBytes],
                             addr f.bytes[KeysAt + i * KeyBytes], KeyBytes) >= 0:
        return nil
    prev = n
  if prev != count:
    return nil
  f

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

proc writeRidx*(dir: string, segId: uint32, entries: var seq[RidxEntry]) =
  ## Atomic: temporary file, `fsync`, `rename`, directory `fsync`.
  entries.sort(proc(a, b: RidxEntry): int =
    cmpMem(unsafeAddr a.key[0], unsafeAddr b.key[0], KeyBytes))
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

proc state*(s: SealedSegment, i: int): uint8 {.inline.} =
  (s.states[i shr 2] shr (2 * (i and 3))) and 3'u8

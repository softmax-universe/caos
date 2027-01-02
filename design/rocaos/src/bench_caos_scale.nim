## `index.snap` scaling curve: one `/object` store grown through the requested sizes, measured
## against a loose-object directory holding the same objects.

import std/[json, monotimes, os, random, tables]
import ./[rocaos_store, rocaos_disk, bench_caos_trace]

const
  ScaleSegmentBytes = 1'i64 * 1024 * 1024
  TailWrites = 50
  ReadSamples = 200

proc openScale(dir: string): RoCaosDiskStore =
  openRoCaosDiskStore(dir, syncEveryCommit = false, maxSegmentBytes = ScaleSegmentBytes)

proc scaleBody(rng: var Rand, templates: seq[seq[byte]], n: int): seq[byte] =
  ## Variants of a few templates, so that records are zlib-compressed or delta-encoded.
  result = templates[rng.rand(templates.high)]
  result.add(toBytes("\nitem " & $n & " " & $rng.rand(1_000_000_000) & "\n"))

proc runScale*(workDir: string, sizes: openArray[int]): JsonNode =
  var rng = initRand(0x5CA1E'i64)
  var templates: seq[seq[byte]]
  for _ in 0 ..< 32:
    templates.add(makeText(rng, rng.rand(96 .. 400)))
  let storeDir = workDir / "scale_store"
  let looseDir = workDir / "scale_loose"
  createDir(looseDir)

  var objects: seq[TraceObj]
  var looseCount, looseFsyncs, made = 0
  var rows = newJArray()

  proc newObject(): TraceObj =
    let body = scaleBody(rng, templates, made)
    inc made
    TraceObj(kind: gokBlob, oid: oidOf(gokBlob, body), body: body)

  proc post(ds: RoCaosDiskStore, o: TraceObj) =
    let res = ds.postGitObject160(o.kind, o.body)
    doAssert res.ok and res.oid160 == o.oid, "post failed: " & res.err

  proc readLatency(ds: RoCaosDiskStore): JsonNode =
    # Without replacement, so that no sample hits a payload cached by an earlier one.
    var picks = newSeq[int](objects.len)
    for i in 0 ..< picks.len: picks[i] = i
    rng.shuffle(picks)
    var us: seq[float]
    for k in 0 ..< min(ReadSamples, picks.len):
      let o = objects[picks[k]]
      let t0 = getMonoTime()
      let got = ds.getGitObject160(o.oid, countTouch = false)
      us.add(msSince(t0) * 1000.0)
      doAssert got.ok and got.content == o.body, "GET mismatch"
    latencyJson(us)

  for size in sizes:
    var ds = openScale(storeDir)
    var t0 = getMonoTime()
    while objects.len < size:
      let o = newObject()
      ds.post(o)
      objects.add(o)
      if objects.len mod 1000 == 0:
        ds.syncOrdered()
    ds.syncOrdered()
    let populateMs = msSince(t0)
    let indexed = objects.len
    var deltaRecords, zlibRecords = 0
    for meta in ds.packObjectLocs.values:
      if isDeltaKind(meta.rpkKind): inc deltaRecords
      if (meta.rpkKind and PackFlagZlib) != 0'u8: inc zlibRecords
    t0 = getMonoTime()
    ds.writeIndexSnapshot()
    let snapWriteMs = msSince(t0)
    ds.close()
    let snapBytes = getFileSize(storeDir / IndexSnapshotFileName)

    t0 = getMonoTime()
    ds = openScale(storeDir)
    let snapMs = msSince(t0)
    doAssert ds.lastRecovery.usedIndexSnapshot and ds.lastRecovery.walRecordsReplayed == 0
    let gets = readLatency(ds)
    for _ in 0 ..< TailWrites:
      let o = newObject()
      ds.post(o)
      objects.add(o)
    ds.close()

    t0 = getMonoTime()
    ds = openScale(storeDir)
    let tailMs = msSince(t0)
    doAssert ds.lastRecovery.usedIndexSnapshot
    doAssert ds.lastRecovery.walRecordsReplayed >= TailWrites
    ds.close()

    removeFile(storeDir / IndexSnapshotFileName)
    t0 = getMonoTime()
    ds = openScale(storeDir)
    let coldMs = msSince(t0)
    doAssert not ds.lastRecovery.usedIndexSnapshot
    ds.close()

    # Loose baseline: the same `indexed` objects, written without fsync (only reads are timed).
    while looseCount < indexed:
      let o = objects[looseCount]
      discard looseWrite(looseDir, o.oid, framed(o.kind, o.body), false, looseFsyncs)
      inc looseCount
    t0 = getMonoTime()
    discard dirExists(looseDir)
    let looseOpenMs = msSince(t0)
    t0 = getMonoTime()
    discard measureDirPhysicalDisk(looseDir)
    let looseScanMs = msSince(t0)
    var looseUs: seq[float]
    for _ in 0 ..< ReadSamples:
      let o = objects[rng.rand(indexed - 1)]
      let t1 = getMonoTime()
      let raw = looseRead(looseDir, o.oid)
      looseUs.add(msSince(t1) * 1000.0)
      doAssert raw.len > o.body.len

    rows.add(%*{
      "indexed_objects": indexed, "delta_records": deltaRecords, "zlib_records": zlibRecords,
      "populate_ms": populateMs, "index_snap_bytes": snapBytes,
      "index_snap_write_ms": snapWriteMs, "index_snap_reopen_ms": snapMs,
      "index_snap_plus_50_tail_reopen_ms": tailMs, "cold_wal_replay_reopen_ms": coldMs,
      "cold_replay_over_index_snap_x": coldMs / max(snapMs, 0.001),
      "get_after_snap_reopen": gets,
      "loose_open_ms": looseOpenMs, "loose_full_directory_scan_ms": looseScanMs,
      "loose_get": latencyJson(looseUs)})

  proc slope(key: string): float =
    let a = rows[0]
    let b = rows[rows.len - 1]
    let dn = b["indexed_objects"].getInt - a["indexed_objects"].getInt
    (b[key].getFloat - a[key].getFloat) * 1000.0 / float(max(1, dn))

  %*{"rows": rows,
     "slope_ms_per_1000_objects_first_to_last": {
       "index_snap_reopen": slope("index_snap_reopen_ms"),
       "cold_wal_replay_reopen": slope("cold_wal_replay_reopen_ms"),
       "loose_full_directory_scan": slope("loose_full_directory_scan_ms")},
     "note": "Reopen timings run with a warm page cache. Loose open needs no index; the directory scan is what enumerating it costs."}

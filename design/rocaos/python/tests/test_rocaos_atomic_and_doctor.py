"""``Store.write_batch`` ref updates and pack staging, reader refs and ``Reader.doctor``."""

import hashlib
import tempfile
import unittest
import zlib

import rocaos


def _pack(blob: bytes) -> bytes:
    """A Git Pack v2 stream of one blob shorter than 16 bytes."""
    assert len(blob) < 16
    data = b"PACK\0\0\0\x02\0\0\0\x01" + bytes([0x30 | len(blob)]) + zlib.compress(blob)
    return data + hashlib.sha1(data).digest()


class AtomicBatchAndDoctorTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.store = rocaos.Store.open(self.dir.name)

    def tearDown(self):
        self.store.close()
        self.dir.cleanup()

    def test_objects_and_refs_commit_together_or_not_at_all(self):
        old = self.store.post_blob(b"old")
        self.store.cas_ref("refs/tags/kept", old, "")
        packed = hashlib.sha1(b"blob 6\0packed").hexdigest()

        with self.assertRaises(rocaos.RocaosCasConflictError):
            with self.store.write_batch() as batch:
                new = batch.post_blob(b"new")
                batch.ingest_pack_sha1(_pack(b"packed"))
                batch.cas_ref_sha1("refs/tags/new", new, "")
                batch.cas_ref_sha1("refs/tags/kept", new, new)  # stale
        self.assertEqual(self.store.head_object(new), rocaos.HeadStatus.MISSING)
        self.assertEqual(self.store.head_object(packed), rocaos.HeadStatus.MISSING)
        with self.assertRaises(rocaos.RocaosNotFoundError):
            self.store.get_ref("refs/tags/new")

        with self.store.write_batch() as batch:
            info = batch.ingest_pack_sha1(_pack(b"packed"))
            batch.cas_ref_sha1("refs/tags/new", packed, "")
            batch.delete_ref_sha1("refs/tags/kept", old)
            wide = batch.post_blob(b"wide", algo="sha256")
            batch.cas_ref_sha256("refs/tags/wide", wide, "")
        self.assertEqual(info.object_count, 1)
        with self.assertRaises(rocaos.RocaosInvalidArgError):
            batch.cas_ref_sha1("refs/tags/late", packed)

        with self.store.reader() as reader:
            self.assertEqual(reader.get_ref_sha1("refs/tags/new"), packed)
            self.assertEqual(reader.get_ref_sha256("refs/tags/wide"), wide)
            self.assertEqual(
                [(r.name, r.algo) for r in reader.list_refs()],
                [("refs/tags/new", "sha1"), ("refs/tags/wide", "sha256")],
            )
            with self.assertRaises(rocaos.RocaosNotFoundError):
                reader.get_ref("refs/tags/kept")

        with self.store.write_batch() as batch:
            batch.delete_ref_sha256("refs/tags/wide", wide)
        with self.assertRaises(rocaos.RocaosNotFoundError):
            self.store.get_ref("refs/tags/wide", algo="sha256")

    def test_doctor_reads_a_snapshot_while_the_store_is_written(self):
        kept = self.store.post_blob(b"kept")
        self.store.cas_ref("refs/tags/kept", kept, "")
        self.store.post_blob(b"loose")
        with self.store.reader() as reader:
            self.store.post_blob(b"later")
            report = reader.doctor()
            self.assertTrue(report.healthy, report.errors)
            self.assertEqual((report.live_objects, report.would_tombstone), (2, 1))
            self.assertEqual(report.scrub.records_verified, 2)
            self.assertIsNone(reader.doctor(full_scrub=False).scrub)


if __name__ == "__main__":
    unittest.main()

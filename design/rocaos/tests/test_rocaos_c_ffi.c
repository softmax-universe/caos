/* End-to-End C ABI / Rust-FFI Static Library Test for `librocaos.a` (`include/rocaos.h`).
 *
 * Exercises:
 *   1. `rocaos_open` on `ext4` with `4 KiB` rolling slab segments (`pack_delta.000001.slab`..).
 *   2. `rocaos_post_object_sha256`, `rocaos_head_object_sha256`, `rocaos_get_object_sha256`,
 *      and `rocaos_free_buffer` across `blob`, `tree` (incl. `160000` gitlink), and `commit`.
 *   3. `P2` write-barrier closure rejection on missing children and malformed headers.
 *   4. `P8` compare-and-swap ref updates (`rocaos_cas_ref_sha256`, `rocaos_get_ref_sha256`,
 *      `rocaos_delete_ref_sha256`).
 *   5. `P5` tombstone revival (`410 Gone, Recoverable -> 200 OK`), `P1` `160000` gitlink
 *      survival across two-stage GC, zero-live segment unlinking, and `rocaos_compact_segments`.
 *   6. `rocaos_write_snapshot`, `rocaos_close`, fast `index.snap` cold reopen, and
 *      `rocaos_get_recovery_info` (`used_index_snapshot == 1`).
 */

#include <assert.h>
#include <dirent.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include "../include/rocaos.h"

_Static_assert(sizeof(rocaos_compaction_stats_t) == 32, "rocaos_compaction_stats_t must be 32 bytes");
_Static_assert(sizeof(rocaos_recovery_info_t) == 24, "rocaos_recovery_info_t must be 24 bytes");

static int hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void hex64_to_bytes32(const char* hex64, uint8_t out[32]) {
    for (int i = 0; i < 32; ++i) {
        int hi = hex_val(hex64[2 * i]);
        int lo = hex_val(hex64[2 * i + 1]);
        assert(hi >= 0 && lo >= 0);
        out[i] = (uint8_t)((hi << 4) | lo);
    }
}

static uint8_t* frame_git_object(const char* kind, const uint8_t* body, size_t body_len, size_t* out_len) {
    char hdr[64];
    int hdr_len = snprintf(hdr, sizeof(hdr), "%s %zu", kind, body_len);
    assert(hdr_len > 0 && (size_t)hdr_len + 1 < sizeof(hdr));
    size_t total = (size_t)hdr_len + 1 + body_len;
    uint8_t* buf = (uint8_t*)malloc(total);
    assert(buf != NULL);
    memcpy(buf, hdr, (size_t)hdr_len);
    buf[hdr_len] = 0;
    if (body_len > 0) {
        memcpy(buf + hdr_len + 1, body, body_len);
    }
    *out_len = total;
    return buf;
}

static size_t append_tree_entry(uint8_t* dst, const char* mode, const char* name, const char* hex64) {
    size_t mlen = strlen(mode);
    size_t nlen = strlen(name);
    memcpy(dst, mode, mlen);
    dst[mlen] = ' ';
    memcpy(dst + mlen + 1, name, nlen);
    dst[mlen + 1 + nlen] = '\0';
    hex64_to_bytes32(hex64, dst + mlen + 1 + nlen + 1);
    return mlen + 1 + nlen + 1 + 32;
}

int main(int argc, char** argv) {
    char dir_buf[256];
    if (argc >= 2) {
        snprintf(dir_buf, sizeof(dir_buf), "%s", argv[1]);
    } else {
        snprintf(dir_buf, sizeof(dir_buf), "/tmp/rocaos_c_ffi_test_%d", (int)getpid());
    }

    rocaos_store_t* store = NULL;
    int32_t rc = rocaos_open(dir_buf, /*grace_epochs=*/2, /*max_segment_bytes=*/4096, /*sync_every_commit=*/1, &store);
    assert(rc == ROCAOS_OK && store != NULL);

    /* 1. Reject malformed Git object header and oversized raw_len (> 128 MiB) cleanly without crashing */
    char tmp_hex[65];
    const char* bad_obj = "bogus 12\0abc";
    rc = rocaos_post_object_sha256(store, (const uint8_t*)bad_obj, 12, tmp_hex);
    assert(rc == ROCAOS_ERR_INVALID_ARG);
    assert(strlen(rocaos_last_error()) > 0);

    rc = rocaos_post_object_sha256(store, (const uint8_t*)bad_obj, (size_t)(129ULL * 1024ULL * 1024ULL), tmp_hex);
    assert(rc == ROCAOS_ERR_INVALID_ARG);

    /* 2. Reject P2 closure violation (tree referencing missing child blob) */
    uint8_t missing_tree_body[128];
    const char* fake_oid = "1111111111111111111111111111111111111111111111111111111111111111";
    size_t mt_len = append_tree_entry(missing_tree_body, "100644", "missing.txt", fake_oid);
    size_t mt_raw_len = 0;
    uint8_t* mt_raw = frame_git_object("tree", missing_tree_body, mt_len, &mt_raw_len);
    rc = rocaos_post_object_sha256(store, mt_raw, mt_raw_len, tmp_hex);
    assert(rc == ROCAOS_ERR_CLOSURE);
    free(mt_raw);

    /* 3. Post submodule blob -> tree -> commit (`sub_commit_hex`) */
    const char* sub_text = "submodule-pinned-source-v1\n";
    size_t sub_blob_raw_len = 0;
    uint8_t* sub_blob_raw = frame_git_object("blob", (const uint8_t*)sub_text, strlen(sub_text), &sub_blob_raw_len);
    char sub_blob_hex[65];
    assert(rocaos_post_object_sha256(store, sub_blob_raw, sub_blob_raw_len, sub_blob_hex) == ROCAOS_OK);
    free(sub_blob_raw);

    uint8_t sub_tree_body[128];
    size_t st_len = append_tree_entry(sub_tree_body, "100644", "lib.nim", sub_blob_hex);
    size_t st_raw_len = 0;
    uint8_t* st_raw = frame_git_object("tree", sub_tree_body, st_len, &st_raw_len);
    char sub_tree_hex[65];
    assert(rocaos_post_object_sha256(store, st_raw, st_raw_len, sub_tree_hex) == ROCAOS_OK);
    free(st_raw);

    char sub_commit_body[512];
    int sc_len = snprintf(sub_commit_body, sizeof(sub_commit_body),
        "tree %s\n"
        "author CAOS Worker <worker@caos.local> 1735000000 +0000\n"
        "committer CAOS Worker <worker@caos.local> 1735000000 +0000\n"
        "\n"
        "Import source snapshot\n",
        sub_tree_hex);
    assert(sc_len > 0);
    size_t sc_raw_len = 0;
    uint8_t* sc_raw = frame_git_object("commit", (const uint8_t*)sub_commit_body, (size_t)sc_len, &sc_raw_len);
    char sub_commit_hex[65];
    assert(rocaos_post_object_sha256(store, sc_raw, sc_raw_len, sub_commit_hex) == ROCAOS_OK);
    free(sc_raw);

    /* 4. Post 8 x 1,800 B blobs across multiple 4 KiB rolling slab segments; keep only blob #7 live! */
    char rolling_hex[8][65];
    for (int i = 0; i < 8; ++i) {
        uint8_t payload[1800];
        for (size_t j = 0; j < sizeof(payload); ++j) {
            payload[j] = (uint8_t)((i * 37 + j * 13) & 0xFF);
        }
        size_t rlen = 0;
        uint8_t* robj = frame_git_object("blob", payload, sizeof(payload), &rlen);
        assert(rocaos_post_object_sha256(store, robj, rlen, rolling_hex[i]) == ROCAOS_OK);
        free(robj);
        assert(rocaos_head_object_sha256(store, rolling_hex[i], 1) == ROCAOS_HEAD_LIVE);
    }

    rocaos_recovery_info_t rinfo;
    assert(rocaos_get_recovery_info(store, &rinfo) == ROCAOS_OK);
    assert(rinfo.active_seg_id >= 4);

    /* 5. Test P5 tombstone revival on an unpinned blob */
    const char* rev_text = "revivable-tombstone-artifact";
    size_t rev_raw_len = 0;
    uint8_t* rev_raw = frame_git_object("blob", (const uint8_t*)rev_text, strlen(rev_text), &rev_raw_len);
    char rev_blob_hex[65];
    assert(rocaos_post_object_sha256(store, rev_raw, rev_raw_len, rev_blob_hex) == ROCAOS_OK);

    int32_t tombstoned = 0;
    assert(rocaos_gc_stage1(store, &tombstoned) == ROCAOS_OK);
    assert(tombstoned >= 8);
    assert(rocaos_head_object_sha256(store, rev_blob_hex, 0) == ROCAOS_HEAD_TOMBSTONED);

    /* Build superproject session tree referencing `rolling_hex[7]`, `rev_blob_hex` (reviving it!),
     * AND `160000` gitlink to `sub_commit_hex` (also reviving its closure!) */
    uint8_t super_tree_body[512];
    size_t sup_off = 0;
    sup_off += append_tree_entry(super_tree_body + sup_off, "100644", "artifact.bin", rolling_hex[7]);
    sup_off += append_tree_entry(super_tree_body + sup_off, "100644", "revived.txt", rev_blob_hex);
    sup_off += append_tree_entry(super_tree_body + sup_off, "160000", "src_repo", sub_commit_hex);

    size_t sup_tree_raw_len = 0;
    uint8_t* sup_tree_raw = frame_git_object("tree", super_tree_body, sup_off, &sup_tree_raw_len);
    char sup_tree_hex[65];
    assert(rocaos_post_object_sha256(store, sup_tree_raw, sup_tree_raw_len, sup_tree_hex) == ROCAOS_OK);
    free(sup_tree_raw);

    /* Both `rev_blob_hex` and `sub_commit_hex` (+ `sub_blob_hex`) must now be revived to LIVE! */
    assert(rocaos_head_object_sha256(store, rev_blob_hex, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_head_object_sha256(store, sub_commit_hex, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_head_object_sha256(store, sub_blob_hex, 0) == ROCAOS_HEAD_LIVE);

    char sup_commit1_body[512];
    int sc1_len = snprintf(sup_commit1_body, sizeof(sup_commit1_body),
        "tree %s\n"
        "author CAOS Session <session@caos.local> 1735000100 +0000\n"
        "committer CAOS Session <session@caos.local> 1735000100 +0000\n"
        "\n"
        "Session commit 1\n",
        sup_tree_hex);
    size_t sc1_raw_len = 0;
    uint8_t* sc1_raw = frame_git_object("commit", (const uint8_t*)sup_commit1_body, (size_t)sc1_len, &sc1_raw_len);
    char sup_commit1_hex[65];
    assert(rocaos_post_object_sha256(store, sc1_raw, sc1_raw_len, sup_commit1_hex) == ROCAOS_OK);
    free(sc1_raw);

    char sup_commit2_body[640];
    int sc2_len = snprintf(sup_commit2_body, sizeof(sup_commit2_body),
        "tree %s\n"
        "parent %s\n"
        "author CAOS Session <session@caos.local> 1735000200 +0000\n"
        "committer CAOS Session <session@caos.local> 1735000200 +0000\n"
        "\n"
        "Session commit 2\n",
        sup_tree_hex, sup_commit1_hex);
    size_t sc2_raw_len = 0;
    uint8_t* sc2_raw = frame_git_object("commit", (const uint8_t*)sup_commit2_body, (size_t)sc2_len, &sc2_raw_len);
    char sup_commit2_hex[65];
    assert(rocaos_post_object_sha256(store, sc2_raw, sc2_raw_len, sup_commit2_hex) == ROCAOS_OK);

    /* 6. Compare-and-Swap (`P8`) ref pinning */
    assert(rocaos_cas_ref_sha256(store, "refs/sessions/s1", sup_commit1_hex, "") == ROCAOS_OK);
    assert(rocaos_cas_ref_sha256(store, "refs/sessions/s1", sup_commit2_hex, "") == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_cas_ref_sha256(store, "refs/sessions/s1", sup_commit2_hex, fake_oid) == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_cas_ref_sha256(store, "refs/sessions/s1", sup_commit2_hex, sup_commit1_hex) == ROCAOS_OK);

    char ref_got[65];
    assert(rocaos_get_ref_sha256(store, "refs/sessions/s1", ref_got) == ROCAOS_OK);
    assert(strcmp(ref_got, sup_commit2_hex) == 0);

    /* 7. Run two-stage GC across grace window + sparse compaction:
     *    - Unpinned `rolling_hex[0..6]` expire and their sealed segments are physically unlinked!
     *    - `sub_commit_hex` (reachable ONLY via `160000` gitlink!) SURVIVES! */
    assert(rocaos_advance_epoch(store) == ROCAOS_OK);
    assert(rocaos_advance_epoch(store) == ROCAOS_OK);
    int32_t reclaimed = 0;
    assert(rocaos_gc_stage2(store, &reclaimed) == ROCAOS_OK);
    assert(reclaimed >= 7);

    for (int i = 0; i < 7; ++i) {
        assert(rocaos_head_object_sha256(store, rolling_hex[i], 0) == ROCAOS_HEAD_MISSING);
    }
    assert(rocaos_head_object_sha256(store, rolling_hex[7], 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_head_object_sha256(store, sub_commit_hex, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_head_object_sha256(store, sub_blob_hex, 0) == ROCAOS_HEAD_LIVE);

    rocaos_compaction_stats_t cstats;
    assert(rocaos_compact_segments(store, 0.75, &cstats) == ROCAOS_OK);

    /* 8. Write `index.snap` on close, reopen cold via C ABI, verify `used_index_snapshot == 1` */
    assert(rocaos_close(store, /*write_snapshot=*/1) == ROCAOS_OK);
    store = NULL;

    assert(rocaos_open(dir_buf, 2, 4096, 1, &store) == ROCAOS_OK && store != NULL);
    assert(rocaos_get_recovery_info(store, &rinfo) == ROCAOS_OK);
    assert(rinfo.used_index_snapshot == 1);
    assert(rinfo.had_truncation == 0);
    assert(rinfo.wal_records_replayed == 0);

    uint8_t* got_bytes = NULL;
    size_t got_len = 0;
    int32_t got_kind = -1;
    assert(rocaos_get_object_sha256(store, sup_commit2_hex, &got_bytes, &got_len, &got_kind) == ROCAOS_OK);
    assert(got_kind == ROCAOS_OBJ_COMMIT);
    assert(got_len == sc2_raw_len && memcmp(got_bytes, sc2_raw, sc2_raw_len) == 0);
    rocaos_free_buffer(got_bytes);
    free(sc2_raw);

    got_bytes = NULL;
    got_len = 0;
    got_kind = -1;
    assert(rocaos_get_object_sha256(store, rev_blob_hex, &got_bytes, &got_len, &got_kind) == ROCAOS_OK);
    assert(got_kind == ROCAOS_OBJ_BLOB);
    assert(got_len == rev_raw_len && memcmp(got_bytes, rev_raw, rev_raw_len) == 0);
    rocaos_free_buffer(got_bytes);
    free(rev_raw);

    /* Verify gitlinked submodule blob still reads back intact after snapshot reopen */
    got_bytes = NULL;
    assert(rocaos_get_object_sha256(store, sub_blob_hex, &got_bytes, &got_len, &got_kind) == ROCAOS_OK);
    assert(got_kind == ROCAOS_OBJ_BLOB && got_len > strlen(sub_text));
    rocaos_free_buffer(got_bytes);

    /* Test ref deletion with CAS check */
    assert(rocaos_delete_ref_sha256(store, "refs/sessions/s1", fake_oid) == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_delete_ref_sha256(store, "refs/sessions/s1", sup_commit2_hex) == ROCAOS_OK);
    assert(rocaos_get_ref_sha256(store, "refs/sessions/s1", ref_got) == ROCAOS_ERR_NOT_FOUND);

    assert(rocaos_close(store, 0) == ROCAOS_OK);
    /* Double-close or use-after-close on stale handle pointer must return ROCAOS_ERR_INVALID_ARG without double-GC_unref! */
    assert(rocaos_close(store, 0) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_get_recovery_info(store, &rinfo) == ROCAOS_ERR_INVALID_ARG);

    /* 9. Mid-file corruption refusal (`ROCAOS_ERR_CORRUPTION` == -6) with zero on-disk changes:
     *    Corrupt `index.snap` (forcing cold fallback) AND flip a byte inside an early `handles.wal`
     *    frame followed by valid frames; verify `rocaos_open` returns `ROCAOS_ERR_CORRUPTION`
     *    without unlinking `index.snap` or truncating any slab/WAL file! */
    {
        char snap_path[320], wal_path[320];
        snprintf(snap_path, sizeof(snap_path), "%s/index.snap", dir_buf);
        snprintf(wal_path, sizeof(wal_path), "%s/handles.wal", dir_buf);

        FILE* fsnap = fopen(snap_path, "r+b");
        assert(fsnap != NULL);
        uint8_t b0 = 0;
        assert(fseek(fsnap, 10L, SEEK_SET) == 0 && fread(&b0, 1, 1, fsnap) == 1);
        b0 ^= 0xFFu;
        assert(fseek(fsnap, 10L, SEEK_SET) == 0 && fwrite(&b0, 1, 1, fsnap) == 1);
        fclose(fsnap);

        FILE* fwal = fopen(wal_path, "r+b");
        assert(fwal != NULL);
        uint8_t bw = 0;
        assert(fseek(fwal, 20L, SEEK_SET) == 0 && fread(&bw, 1, 1, fwal) == 1);
        bw ^= 0x55u;
        assert(fseek(fwal, 20L, SEEK_SET) == 0 && fwrite(&bw, 1, 1, fwal) == 1);
        fclose(fwal);

        /* Order-independent XOR/sum of per-file FNV-1a(name + size + content) across `dir_buf` */
        uint64_t xor_before = 0, sum_before = 0;
        int files_before = 0;
        DIR* dp = opendir(dir_buf);
        assert(dp != NULL);
        struct dirent* ent;
        while ((ent = readdir(dp)) != NULL) {
            if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
            char p[512];
            snprintf(p, sizeof(p), "%s/%s", dir_buf, ent->d_name);
            struct stat st;
            assert(stat(p, &st) == 0);
            if (!S_ISREG(st.st_mode)) continue;
            files_before++;
            uint64_t fh = 1469598103934665603ULL;
            for (const char* s = ent->d_name; *s; ++s) {
                fh = (fh ^ (uint8_t)(*s)) * 1099511628211ULL;
            }
            fh = (fh ^ (uint64_t)st.st_size) * 1099511628211ULL;
            FILE* fp = fopen(p, "rb");
            assert(fp != NULL);
            int ch;
            while ((ch = fgetc(fp)) != EOF) {
                fh = (fh ^ (uint8_t)ch) * 1099511628211ULL;
            }
            fclose(fp);
            xor_before ^= fh;
            sum_before += fh;
        }
        closedir(dp);
        assert(files_before >= 3);

        rocaos_store_t* bad_store = NULL;
        int32_t bad_rc = rocaos_open(dir_buf, 2, 4096, 1, &bad_store);
        assert(bad_rc == ROCAOS_ERR_CORRUPTION);
        assert(bad_store == NULL);
        assert(strlen(rocaos_last_error()) > 0);

        uint64_t xor_after = 0, sum_after = 0;
        int files_after = 0;
        dp = opendir(dir_buf);
        assert(dp != NULL);
        while ((ent = readdir(dp)) != NULL) {
            if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
            char p[512];
            snprintf(p, sizeof(p), "%s/%s", dir_buf, ent->d_name);
            struct stat st;
            assert(stat(p, &st) == 0);
            if (!S_ISREG(st.st_mode)) continue;
            files_after++;
            uint64_t fh = 1469598103934665603ULL;
            for (const char* s = ent->d_name; *s; ++s) {
                fh = (fh ^ (uint8_t)(*s)) * 1099511628211ULL;
            }
            fh = (fh ^ (uint64_t)st.st_size) * 1099511628211ULL;
            FILE* fp = fopen(p, "rb");
            assert(fp != NULL);
            int ch;
            while ((ch = fgetc(fp)) != EOF) {
                fh = (fh ^ (uint8_t)ch) * 1099511628211ULL;
            }
            fclose(fp);
            xor_after ^= fh;
            sum_after += fh;
        }
        closedir(dp);
        struct stat st_snap;
        assert(stat(snap_path, &st_snap) == 0);
        assert(files_after == files_before);
        assert(xor_after == xor_before && sum_after == sum_before);
    }

    printf("  -> C FFI test_rocaos_c_ffi PASS (rolling 4 KiB slabs, P1 gitlink GC, P2 closure, P5 revival, P8 CAS refs, RIS1 index.snap reopen, ROCAOS_ERR_CORRUPTION zero-mutation refusal, ABI hardening).\n");
    return 0;
}

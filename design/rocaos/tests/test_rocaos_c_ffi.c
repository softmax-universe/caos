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
 *   7. `rocaos_checkpoint_tree` historical root/interior reads in both namespaces.
 *   8. The `*_sha1` entrypoints: closure errors, namespace separation, CAS refs, gitlink GC, reopen.
 */

#include <assert.h>
#include <dirent.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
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

static size_t append_sha1_entry(uint8_t* dst, const char* mode, const char* name, const char* hex40) {
    size_t off = (size_t)sprintf((char*)dst, "%s %s", mode, name) + 1;
    for (int i = 0; i < 20; ++i) {
        dst[off + i] = (uint8_t)((hex_val(hex40[2 * i]) << 4) | hex_val(hex40[2 * i + 1]));
    }
    return off + 20;
}

static void post_sha1(rocaos_store_t* store, const char* kind, const void* body, size_t len, char out[41]) {
    size_t raw_len = 0;
    uint8_t* raw = frame_git_object(kind, (const uint8_t*)body, len, &raw_len);
    int32_t rc = rocaos_post_object_sha1(store, raw, raw_len, out);
    assert(rc == ROCAOS_OK && strlen(out) == 40);
    free(raw);
}

static void test_sha1_abi(const char* dir) {
    rocaos_store_t* store = NULL;
    assert(rocaos_open(dir, 2, 4096, 1, &store) == ROCAOS_OK);

    char blob[41], tree[41], commit[41], super_tree[41], super_commit[41], got_ref[41];
    post_sha1(store, "blob", "hello\n", 6, blob);
    assert(strcmp(blob, "ce013625030ba8dba906f756967f9e9ca394464a") == 0);

    uint8_t body[256];
    size_t n = append_sha1_entry(body, "100644", "hello.txt", blob);
    post_sha1(store, "tree", body, n, tree);
    char text[512];
    int len = snprintf(text, sizeof(text),
        "tree %s\nauthor A <a@b> 1735000000 +0000\ncommitter A <a@b> 1735000000 +0000\n\nsub\n", tree);
    post_sha1(store, "commit", text, (size_t)len, commit);
    n = append_sha1_entry(body, "160000", "module", commit);
    post_sha1(store, "tree", body, n, super_tree);
    len = snprintf(text, sizeof(text),
        "tree %s\nauthor A <a@b> 1735000000 +0000\ncommitter A <a@b> 1735000000 +0000\n\nsuper\n", super_tree);
    post_sha1(store, "commit", text, (size_t)len, super_commit);

    /* Errors: closure, NULL, malformed hex, SHA-256 API not seeing SHA-1 objects. */
    const char* missing = "1111111111111111111111111111111111111111";
    n = append_sha1_entry(body, "100644", "m", missing);
    size_t raw_len = 0;
    uint8_t* raw = frame_git_object("tree", body, n, &raw_len);
    char tmp[41];
    assert(rocaos_post_object_sha1(store, raw, raw_len, tmp) == ROCAOS_ERR_CLOSURE);
    free(raw);
    assert(rocaos_post_object_sha1(store, NULL, 4, tmp) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_head_object_sha1(store, "abc", 0) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_head_object_sha1(store, missing, 0) == ROCAOS_HEAD_MISSING);
    char widened[65];
    snprintf(widened, sizeof(widened), "%s%s", blob, "00526f43414f532d53484131");
    assert(rocaos_head_object_sha256(store, widened, 0) == ROCAOS_HEAD_MISSING);
    assert(rocaos_cas_ref_sha256(store, "refs/x", widened, NULL) == ROCAOS_ERR_CLOSURE);

    const char* zeros = "0000000000000000000000000000000000000000";
    assert(rocaos_cas_ref_sha1(store, "refs/heads/main", missing, NULL) == ROCAOS_ERR_CLOSURE);
    assert(rocaos_cas_ref_sha1(store, "refs/heads/main", super_commit, zeros) == ROCAOS_OK);
    assert(rocaos_cas_ref_sha1(store, "refs/heads/main", super_commit, "") == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_get_ref_sha1(store, "refs/heads/main", got_ref) == ROCAOS_OK);
    assert(strcmp(got_ref, super_commit) == 0);
    char ref256[65];
    assert(rocaos_get_ref_sha256(store, "refs/heads/main", ref256) == ROCAOS_ERR_NOT_FOUND);

    /* The gitlinked commit closure survives two-stage GC. */
    int32_t count = 0;
    assert(rocaos_gc_stage1(store, &count) == ROCAOS_OK);
    assert(rocaos_advance_epoch(store) == ROCAOS_OK);
    assert(rocaos_advance_epoch(store) == ROCAOS_OK);
    assert(rocaos_gc_stage2(store, &count) == ROCAOS_OK);
    assert(rocaos_head_object_sha1(store, blob, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_head_object_sha1(store, commit, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_close(store, 1) == ROCAOS_OK);

    assert(rocaos_open(dir, 2, 4096, 1, &store) == ROCAOS_OK);
    rocaos_recovery_info_t info;
    assert(rocaos_get_recovery_info(store, &info) == ROCAOS_OK && info.used_index_snapshot == 1);
    uint8_t* got = NULL;
    size_t got_len = 0;
    int32_t kind = -1;
    assert(rocaos_get_object_sha1(store, blob, &got, &got_len, &kind) == ROCAOS_OK);
    assert(kind == ROCAOS_OBJ_BLOB && got_len == 13 && memcmp(got, "blob 6\0hello\n", 13) == 0);
    rocaos_free_buffer(got);
    assert(rocaos_get_object_sha1(store, missing, &got, &got_len, &kind) == ROCAOS_ERR_NOT_FOUND);
    assert(got == NULL && got_len == 0);
    assert(rocaos_delete_ref_sha1(store, "refs/heads/main", missing) == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_delete_ref_sha1(store, "refs/heads/main", super_commit) == ROCAOS_OK);
    assert(rocaos_delete_ref_sha1(store, "refs/heads/main", NULL) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_get_ref_sha1(store, "refs/heads/main", got_ref) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_close(store, 0) == ROCAOS_OK);
}

/* Multi-step ordinary /object replay: no handles and no explicit delta bases. The loose baseline
 * is made by Git itself (its normal zlib compressor), and disk accounting uses st_blocks * 512. */
static uint64_t physical_tree(const char* path) {
    struct stat st;
    assert(lstat(path, &st) == 0);
    uint64_t total = (uint64_t)st.st_blocks * 512;
    if (S_ISDIR(st.st_mode)) {
        DIR* dp = opendir(path);
        assert(dp != NULL);
        struct dirent* e;
        while ((e = readdir(dp)) != NULL) {
            if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
            size_t n = strlen(path) + strlen(e->d_name) + 2;
            char* child = malloc(n);
            assert(child != NULL);
            snprintf(child, n, "%s/%s", path, e->d_name);
            total += physical_tree(child);
            free(child);
        }
        closedir(dp);
    }
    return total;
}


/* Hash every byte/name in the flat store directory before/after a refused open. */
static uint64_t store_fingerprint(const char* dir) {
    DIR* dp = opendir(dir);
    assert(dp != NULL);
    uint64_t sum = 0;
    struct dirent* ent;
    while ((ent = readdir(dp)) != NULL) {
        if (!strcmp(ent->d_name, ".") || !strcmp(ent->d_name, "..")) continue;
        char path[1024];
        snprintf(path, sizeof(path), "%s/%s", dir, ent->d_name);
        struct stat st;
        assert(stat(path, &st) == 0 && S_ISREG(st.st_mode));
        uint64_t h = 1469598103934665603ULL;
        for (const char* p = ent->d_name; *p; ++p) h = (h ^ (uint8_t)*p) * 1099511628211ULL;
        FILE* fp = fopen(path, "rb");
        assert(fp != NULL);
        int c;
        while ((c = fgetc(fp)) != EOF) h = (h ^ (uint8_t)c) * 1099511628211ULL;
        fclose(fp);
        sum += h;
    }
    closedir(dp);
    return sum;
}

static void test_framed_corruption(const char* dir, char ids[][2][65], int steps, int sha1) {
    for (int flag = 0x20; flag <= 0x40; flag <<= 1) {
        for (int snapshot = 0; snapshot <= 1; ++snapshot) {
            rocaos_store_t* st = NULL;
            assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_OK);
            assert(rocaos_close(st, 1) == ROCAOS_OK);
            if (!snapshot) {
                char snap[1024];
                snprintf(snap, sizeof(snap), "%s/index.snap", dir);
                assert(unlink(snap) == 0);
            }
            DIR* dp = opendir(dir);
            assert(dp != NULL);
            struct dirent* ent;
            char victim[1024] = {0};
            long offset = 0;
            while (!victim[0] && (ent = readdir(dp)) != NULL) {
                if (strncmp(ent->d_name, "pack_delta.", 11)) continue;
                char path[1024];
                snprintf(path, sizeof(path), "%s/%s", dir, ent->d_name);
                FILE* fp = fopen(path, "rb");
                assert(fp != NULL);
                uint8_t hdr[77];
                long off = 0;
                while (fread(hdr, 1, sizeof(hdr), fp) == sizeof(hdr)) {
                    assert(!memcmp(hdr, "RPK1", 4));
                    uint32_t n = ((uint32_t)hdr[9] << 24) | ((uint32_t)hdr[10] << 16) |
                                 ((uint32_t)hdr[11] << 8) | hdr[12];
                    if ((hdr[4] & flag) && n > 0) {
                        snprintf(victim, sizeof(victim), "%s", path);
                        offset = off + 77;
                        break;
                    }
                    off += 77 + (long)n + 16;
                    assert(fseek(fp, off, SEEK_SET) == 0);
                }
                fclose(fp);
            }
            closedir(dp);
            assert(victim[0]);
            FILE* fp = fopen(victim, "r+b");
            assert(fp != NULL && fseek(fp, offset, SEEK_SET) == 0);
            int original = fgetc(fp);
            assert(original >= 0 && fseek(fp, offset, SEEK_SET) == 0);
            assert(fputc(original ^ 0x5a, fp) >= 0 && fclose(fp) == 0);
            uint64_t before = store_fingerprint(dir);
            uint64_t bytes_before = physical_tree(dir);
            st = NULL;
            if (snapshot) {
                /* A snapshot open does not read old payloads: the read reports the damage. */
                assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_OK);
                int damaged = 0;
                for (int i = 0; i < 2 * steps; ++i) {
                    uint8_t* got = NULL;
                    size_t n = 0;
                    int32_t kind = -1;
                    const char* id = ids[i / 2][i % 2];
                    int32_t rc = sha1 ? rocaos_get_object_sha1(st, id, &got, &n, &kind)
                                      : rocaos_get_object_sha256(st, id, &got, &n, &kind);
                    assert(rc == ROCAOS_OK || (rc == ROCAOS_ERR_CORRUPTION && got == NULL));
                    damaged += rc == ROCAOS_ERR_CORRUPTION;
                    rocaos_free_buffer(got);
                }
                assert(damaged > 0);
                assert(rocaos_close(st, 0) == ROCAOS_OK);
            } else {
                assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_ERR_CORRUPTION && st == NULL);
            }
            assert(store_fingerprint(dir) == before && physical_tree(dir) == bytes_before);
            fp = fopen(victim, "r+b");
            assert(fp != NULL && fseek(fp, offset, SEEK_SET) == 0);
            assert(fputc(original, fp) >= 0 && fclose(fp) == 0);
        }
    }
}

static void test_object_compression(const char* root) {
    enum { STEPS = 40, BLOB_BYTES = 12000, TREE_BYTES = 4096 };
    uint8_t* blobs = malloc(STEPS * BLOB_BYTES);
    uint8_t* trees = malloc(STEPS * TREE_BYTES);
    assert(blobs != NULL && trees != NULL);
    uint32_t rng = 0x6863u;
    for (int i = 0; i < BLOB_BYTES; ++i) {
        rng ^= rng << 13; rng ^= rng >> 17; rng ^= rng << 5;
        blobs[i] = (uint8_t)rng;
    }
    for (int step = 1; step < STEPS; ++step) {
        memcpy(blobs + step * BLOB_BYTES, blobs + (step - 1) * BLOB_BYTES, BLOB_BYTES);
        blobs[step * BLOB_BYTES + 200 + step * 17] ^= (uint8_t)step;
    }
    for (int sha1 = 0; sha1 <= 1; ++sha1) {
        char dir[512], loose[512], file[512], cmd[2048];
        assert(strchr(root, '\'') == NULL);
        assert(snprintf(dir, sizeof(dir), "%s/compressed_%d", root, sha1) > 0);
        assert(snprintf(loose, sizeof(loose), "%s/loose_%d", root, sha1) > 0);
        assert(snprintf(file, sizeof(file), "%s/input_%d", root, sha1) > 0);
        snprintf(cmd, sizeof(cmd), "/usr/bin/git init -q --bare --object-format=%s '%s'", sha1 ? "sha1" : "sha256", loose);
        assert(system(cmd) == 0);
        rocaos_store_t* st = NULL;
        assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_OK);
        char ids[STEPS][2][65];
        size_t tree_lens[STEPS];
        for (int step = 0; step < STEPS; ++step) {
            if (step == STEPS / 2) {
                assert(rocaos_close(st, 1) == ROCAOS_OK);
                assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_OK);
                rocaos_recovery_info_t info;
                assert(rocaos_get_recovery_info(st, &info) == ROCAOS_OK && info.used_index_snapshot);
            }
            for (int kind = 0; kind < 2; ++kind) {
                uint8_t* body;
                size_t len;
                const char* tag = kind ? "tree" : "blob";
                if (!kind) {
                    body = blobs + step * BLOB_BYTES;
                    len = BLOB_BYTES;
                } else {
                    body = trees + step * TREE_BYTES;
                    len = 0;
                    for (int k = 0; k < 24; ++k) {
                        char name[32];
                        snprintf(name, sizeof(name), "file_%03d.bin", k);
                        const char* child = ids[k == 12 ? step : 0][0];
                        len += sha1 ? append_sha1_entry(body + len, "100644", name, child)
                                    : append_tree_entry(body + len, "100644", name, child);
                    }
                    tree_lens[step] = len;
                }
                size_t raw_len;
                uint8_t* raw = frame_git_object(tag, body, len, &raw_len);
                int32_t rc = sha1 ? rocaos_post_object_sha1(st, raw, raw_len, ids[step][kind])
                                  : rocaos_post_object_sha256(st, raw, raw_len, ids[step][kind]);
                assert(rc == ROCAOS_OK);
                free(raw);
                FILE* fp = fopen(file, "wb");
                assert(fp != NULL && fwrite(body, 1, len, fp) == len);
                assert(fclose(fp) == 0);
                snprintf(cmd, sizeof(cmd), "/usr/bin/git --git-dir='%s' hash-object -w -t %s '%s'", loose, tag, file);
                FILE* pipe = popen(cmd, "r");
                assert(pipe != NULL);
                char git_id[80];
                assert(fgets(git_id, sizeof(git_id), pipe) != NULL);
                assert(pclose(pipe) == 0);
                git_id[strcspn(git_id, "\r\n")] = 0;
                assert(strcmp(git_id, ids[step][kind]) == 0);
            }
        }
        assert(rocaos_sync(st) == ROCAOS_OK);
        uint64_t slab_bytes = physical_tree(dir), loose_bytes = physical_tree(loose);
        assert(slab_bytes < loose_bytes);
        printf("  -> C /object SHA-%s physical bytes: slabs=%llu, compressed loose Git=%llu\n",
               sha1 ? "1" : "256", (unsigned long long)slab_bytes, (unsigned long long)loose_bytes);
        assert(rocaos_close(st, 1) == ROCAOS_OK);
        for (int cold = 0; cold < 2; ++cold) {
            if (cold) {
                char snap[1024];
                snprintf(snap, sizeof(snap), "%s/index.snap", dir);
                assert(unlink(snap) == 0);
            }
            assert(rocaos_open(dir, 2, 8192, 1, &st) == ROCAOS_OK);
            for (int step = 0; step < STEPS; ++step) {
                for (int kind = 0; kind < 2; ++kind) {
                    uint8_t* got = NULL;
                    size_t n = 0;
                    int32_t got_kind = -1;
                    int32_t rc = sha1 ? rocaos_get_object_sha1(st, ids[step][kind], &got, &n, &got_kind)
                                      : rocaos_get_object_sha256(st, ids[step][kind], &got, &n, &got_kind);
                    assert(rc == ROCAOS_OK && got_kind == (kind ? ROCAOS_OBJ_TREE : ROCAOS_OBJ_BLOB));
                    size_t want_len;
                    uint8_t* want = frame_git_object(kind ? "tree" : "blob",
                        kind ? trees + step * TREE_BYTES : blobs + step * BLOB_BYTES,
                        kind ? tree_lens[step] : BLOB_BYTES, &want_len);
                    assert(n == want_len && memcmp(got, want, n) == 0);
                    free(want);
                    rocaos_free_buffer(got);
                }
            }
            assert(rocaos_close(st, 0) == ROCAOS_OK);
        }
        test_framed_corruption(dir, ids, STEPS, sha1);
        assert(unlink(file) == 0);
    }
    free(blobs);
    free(trees);
}

/* Damage behind a valid `index.snap` is not scanned at open: the read must report it, not
 * `ROCAOS_ERR_NOT_FOUND`. */
static void test_snapshot_open_corrupt_read(const char* dir) {
    rocaos_store_t* store = NULL;
    assert(rocaos_open(dir, 2, 4096, 1, &store) == ROCAOS_OK);

    char sha1[41], sha256[65];
    post_sha1(store, "blob", "hello\n", 6, sha1);
    size_t raw_len = 0;
    uint8_t* raw = frame_git_object("blob", (const uint8_t*)"world\n", 6, &raw_len);
    assert(rocaos_post_object_sha256(store, raw, raw_len, sha256) == ROCAOS_OK);
    free(raw);
    assert(rocaos_close(store, 1) == ROCAOS_OK);

    /* First payload byte of each record: 77-byte header, 6-byte payload, 16-byte tag. */
    char slab_path[384];
    snprintf(slab_path, sizeof(slab_path), "%s/pack_delta.000001.slab", dir);
    FILE* f = fopen(slab_path, "r+b");
    assert(f != NULL);
    const long flips[2] = {77L, 99L + 77L};
    for (int i = 0; i < 2; ++i) {
        uint8_t b = 0;
        assert(fseek(f, flips[i], SEEK_SET) == 0 && fread(&b, 1, 1, f) == 1);
        b ^= 0xFFu;
        assert(fseek(f, flips[i], SEEK_SET) == 0 && fwrite(&b, 1, 1, f) == 1);
    }
    assert(fclose(f) == 0);
    struct stat before, after;
    assert(stat(slab_path, &before) == 0);

    assert(rocaos_open(dir, 2, 4096, 1, &store) == ROCAOS_OK);
    rocaos_recovery_info_t info;
    assert(rocaos_get_recovery_info(store, &info) == ROCAOS_OK);
    assert(info.used_index_snapshot == 1 && info.had_truncation == 0);

    uint8_t* got = NULL;
    size_t got_len = 0;
    int32_t kind = -1;
    assert(rocaos_get_object_sha1(store, sha1, &got, &got_len, &kind) == ROCAOS_ERR_CORRUPTION);
    assert(got == NULL && got_len == 0);
    assert(strstr(rocaos_last_error(), sha1) != NULL);
    assert(rocaos_get_object_sha256(store, sha256, &got, &got_len, &kind) == ROCAOS_ERR_CORRUPTION);
    assert(got == NULL && got_len == 0);
    assert(strstr(rocaos_last_error(), sha256) != NULL);
    assert(rocaos_head_object_sha1(store, sha1, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_get_object_sha1(store, "1111111111111111111111111111111111111111",
                                  &got, &got_len, &kind) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_close(store, 0) == ROCAOS_OK);
    assert(stat(slab_path, &after) == 0 && after.st_size == before.st_size);
}


static int history_post(rocaos_store_t* st, int sha1, const char* kind,
                        const void* body, size_t len, char out[65]) {
    size_t n;
    uint8_t* raw = frame_git_object(kind, body, len, &n);
    int rc = sha1 ? rocaos_post_object_sha1(st, raw, n, out)
                  : rocaos_post_object_sha256(st, raw, n, out);
    free(raw);
    return rc;
}
static size_t history_entry(int sha1, uint8_t* dst, const char* mode, const char* name, const char* oid) {
    return sha1 ? append_sha1_entry(dst, mode, name, oid) : append_tree_entry(dst, mode, name, oid);
}
static void history_get(rocaos_store_t* st, int sha1, const char* oid, const uint8_t* body, size_t len) {
    uint8_t* got = NULL;
    size_t n = 0, want_len = 0;
    int32_t kind = -1;
    assert((sha1 ? rocaos_head_object_sha1(st, oid, 0) : rocaos_head_object_sha256(st, oid, 0)) == ROCAOS_HEAD_LIVE);
    assert((sha1 ? rocaos_get_object_sha1(st, oid, &got, &n, &kind)
                  : rocaos_get_object_sha256(st, oid, &got, &n, &kind)) == ROCAOS_OK);
    uint8_t* want = frame_git_object("tree", body, len, &want_len);
    assert(kind == ROCAOS_OBJ_TREE && n == want_len && memcmp(got, want, n) == 0);
    free(want);
    rocaos_free_buffer(got);
}
static void test_historical_recipes(const char* base) {
    for (int sha1 = 0; sha1 <= 1; ++sha1) {
        char dir[1024], gitdir[1024], cmd[4096], file[1200], snap[1200];
        snprintf(dir, sizeof(dir), "%s/history%d", base, sha1);
        snprintf(gitdir, sizeof(gitdir), "%s/history_git%d", base, sha1);
        snprintf(cmd, sizeof(cmd), "/usr/bin/git init --bare --object-format=%s '%s' >/dev/null 2>&1",
                 sha1 ? "sha1" : "sha256", gitdir);
        assert(system(cmd) == 0);
        rocaos_store_t* st = NULL;
        assert(rocaos_open(dir, 2, 512, 1, &st) == ROCAOS_OK);
        char a[65], b[65], empty[65], commit[65], roots[4][65], interiors[4][65];
        assert(history_post(st, sha1, "blob", "first", 5, a) == ROCAOS_OK);
        assert(history_post(st, sha1, "blob", "second", 6, b) == ROCAOS_OK);
        assert(rocaos_checkpoint_tree(st, sha1, NULL, 0, empty) == ROCAOS_OK);
        char cb[512];
        int cn = snprintf(cb, sizeof(cb), "tree %s\nauthor T <t@x> 1 +0000\ncommitter T <t@x> 1 +0000\n\ngitlink\n", empty);
        assert(history_post(st, sha1, "commit", cb, (size_t)cn, commit) == ROCAOS_OK);
        uint8_t sub[4][256], root[4][256];
        size_t sn[4], rn[4];
        for (int step = 0; step < 4; ++step) {
            /* Create, overwrite, nested move/curry-equivalent path, then delete file. The C
             * boundary accepts leaf references; rotary handle mutation itself is Nim-tested. */
            const char* oid = step ? b : a;
            const char* name = step >= 2 ? "moved" : "src";
            sn[step] = step == 3 ? 0 : history_entry(sha1, sub[step], "100644", "file", oid);
            rocaos_tree_leaf_t inner = {"file", "100644", oid};
            assert(rocaos_checkpoint_tree(st, sha1, &inner, step == 3 ? 0 : 1, interiors[step]) == ROCAOS_OK);
            rocaos_tree_leaf_t leaves[2] = {{step >= 2 ? "moved/file" : "src/file", "100644", oid},
                                           {"vendor", "160000", commit}};
            if (step == 3) leaves[0] = leaves[1];
            assert(rocaos_checkpoint_tree(st, sha1, leaves, step == 3 ? 1 : 2, roots[step]) == ROCAOS_OK);
            rn[step] = step == 3 ? 0 : history_entry(sha1, root[step], "40000", name, interiors[step]);
            rn[step] += history_entry(sha1, root[step] + rn[step], "160000", "vendor", commit);
            for (int j = 0; j <= step; ++j) {
                history_get(st, sha1, roots[j], root[j], rn[j]);
                history_get(st, sha1, interiors[j], sub[j], sn[j]);
            }
        }
        const char* zero = "0000000000000000000000000000000000000000";
        rocaos_tree_leaf_t bad[] = {{"a/../b", "100644", a}, {"no", "100644", zero}};
        uint64_t before = store_fingerprint(dir);
        assert(rocaos_checkpoint_tree(st, sha1, bad, 1, empty) == ROCAOS_ERR_INVALID_ARG);
        assert(rocaos_checkpoint_tree(st, 7, NULL, 0, empty) == ROCAOS_ERR_INVALID_ARG);
        assert(rocaos_checkpoint_tree(st, sha1, NULL, 1, empty) == ROCAOS_ERR_INVALID_ARG);
        rocaos_tree_leaf_t absent = {"gone", "100644", sha1
            ? "1111111111111111111111111111111111111111"
            : "1111111111111111111111111111111111111111111111111111111111111111"};
        assert(rocaos_checkpoint_tree(st, sha1, &absent, 1, empty) == ROCAOS_ERR_CLOSURE);
        assert(store_fingerprint(dir) == before);
        assert(rocaos_close(st, 1) == ROCAOS_OK);
        for (int cold = 0; cold < 2; ++cold) {
            snprintf(snap, sizeof(snap), "%s/index.snap", dir);
            if (cold) assert(unlink(snap) == 0);
            assert(rocaos_open(dir, 2, 512, 1, &st) == ROCAOS_OK);
            rocaos_recovery_info_t info;
            assert(rocaos_get_recovery_info(st, &info) == ROCAOS_OK && !info.had_truncation);
            assert(info.used_index_snapshot == !cold);
            for (int step = 0; step < 4; ++step) {
                history_get(st, sha1, roots[step], root[step], rn[step]);
                history_get(st, sha1, interiors[step], sub[step], sn[step]);
            }
            assert(rocaos_close(st, 0) == ROCAOS_OK);
        }
        /* Git itself hashes the exact canonical bytes, then fsck checks both namespaces. */
        assert(rocaos_open(dir, 2, 512, 1, &st) == ROCAOS_OK);
        const char* ids[11] = {a, b, empty, commit, roots[0], roots[1], roots[2], roots[3],
                               interiors[0], interiors[1], interiors[2]};
        snprintf(file, sizeof(file), "%s/body", gitdir);
        for (int i = 0; i < 11; ++i) {
            uint8_t* got = NULL;
            size_t n = 0;
            int32_t kind;
            assert((sha1 ? rocaos_get_object_sha1(st, ids[i], &got, &n, &kind)
                         : rocaos_get_object_sha256(st, ids[i], &got, &n, &kind)) == ROCAOS_OK);
            size_t off = strlen((char*)got) + 1;
            FILE* f = fopen(file, "wb");
            assert(f != NULL && fwrite(got + off, 1, n - off, f) == n - off && fclose(f) == 0);
            rocaos_free_buffer(got);
            snprintf(cmd, sizeof(cmd), "/usr/bin/git --git-dir='%s' hash-object -w -t %s '%s'", gitdir,
                     kind == ROCAOS_OBJ_BLOB ? "blob" : kind == ROCAOS_OBJ_TREE ? "tree" : "commit", file);
            FILE* pipe = popen(cmd, "r");
            char out[80];
            assert(pipe != NULL && fgets(out, sizeof(out), pipe) != NULL && pclose(pipe) == 0);
            out[strcspn(out, "\r\n")] = 0;
            assert(strcmp(out, ids[i]) == 0);
        }
        snprintf(cmd, sizeof(cmd), "/usr/bin/git --git-dir='%s' fsck --full >/dev/null 2>&1", gitdir);
        assert(system(cmd) == 0);
        assert(rocaos_close(st, 0) == ROCAOS_OK);
    }
}

static void hash_regular_files_in_dir(const char* dir, int* out_count, uint64_t* out_xor, uint64_t* out_sum) {
    uint64_t x = 0, s = 0;
    int count = 0;
    DIR* dp = opendir(dir);
    assert(dp != NULL);
    struct dirent* ent;
    while ((ent = readdir(dp)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        char p[512];
        snprintf(p, sizeof(p), "%s/%s", dir, ent->d_name);
        struct stat st;
        assert(stat(p, &st) == 0);
        if (!S_ISREG(st.st_mode)) continue;
        count++;
        uint64_t fh = 1469598103934665603ULL;
        for (const char* c = ent->d_name; *c; ++c) {
            fh = (fh ^ (uint8_t)(*c)) * 1099511628211ULL;
        }
        fh = (fh ^ (uint64_t)st.st_size) * 1099511628211ULL;
        FILE* fp = fopen(p, "rb");
        assert(fp != NULL);
        int ch;
        while ((ch = fgetc(fp)) != EOF) {
            fh = (fh ^ (uint8_t)ch) * 1099511628211ULL;
        }
        fclose(fp);
        x ^= fh;
        s += fh;
    }
    closedir(dp);
    *out_count = count;
    *out_xor = x;
    *out_sum = s;
}

/* Corrupt last pack record in active segment followed by valid independent WAL op in same segment
 * (e.g., CAS ref update to older intact object) must refuse with ROCAOS_ERR_CORRUPTION (-6) and
 * leave all files byte-for-byte unchanged on both missing and invalid snapshots. */
static void test_active_seg_last_pack_corrupt_with_later_wal(const char* base_dir) {
    for (int mode = 0; mode < 2; ++mode) {
        char dir[384];
        snprintf(dir, sizeof(dir), "%s_%s", base_dir, mode == 0 ? "missing_snap" : "invalid_snap");
        rocaos_store_t* store = NULL;
        assert(rocaos_open(dir, 2, 65536, 1, &store) == ROCAOS_OK);

        char o1_hex[41], o2_hex[41];
        post_sha1(store, "blob", "older-intact-blob-v1\n", 21, o1_hex);

        char slab_path[448];
        snprintf(slab_path, sizeof(slab_path), "%s/pack_delta.000001.slab", dir);
        struct stat st_o1;
        assert(stat(slab_path, &st_o1) == 0 && st_o1.st_size > 0);

        post_sha1(store, "blob", "last-pack-record-in-active-seg\n", 31, o2_hex);
        struct stat st_o2;
        assert(stat(slab_path, &st_o2) == 0 && st_o2.st_size > st_o1.st_size);

        assert(rocaos_cas_ref_sha1(store, "refs/heads/keep", o1_hex, "") == ROCAOS_OK);
        assert(rocaos_close(store, 1) == ROCAOS_OK);

        char snap_path[448];
        snprintf(snap_path, sizeof(snap_path), "%s/index.snap", dir);
        if (mode == 0) {
            assert(unlink(snap_path) == 0);
        } else {
            FILE* fs = fopen(snap_path, "r+b");
            assert(fs != NULL);
            uint8_t sb = 0;
            assert(fseek(fs, 12L, SEEK_SET) == 0 && fread(&sb, 1, 1, fs) == 1);
            sb ^= 0xFFu;
            assert(fseek(fs, 12L, SEEK_SET) == 0 && fwrite(&sb, 1, 1, fs) == 1);
            assert(fclose(fs) == 0);
        }

        /* Corrupt a byte inside O2 (the last pack record in the active segment) */
        FILE* fp = fopen(slab_path, "r+b");
        assert(fp != NULL);
        long corrupt_off = (long)st_o1.st_size + 24L;
        uint8_t pb = 0;
        assert(fseek(fp, corrupt_off, SEEK_SET) == 0 && fread(&pb, 1, 1, fp) == 1);
        pb ^= 0xAAu;
        assert(fseek(fp, corrupt_off, SEEK_SET) == 0 && fwrite(&pb, 1, 1, fp) == 1);
        assert(fclose(fp) == 0);

        int files_before = 0, files_after = 0;
        uint64_t xor_before = 0, sum_before = 0, xor_after = 0, sum_after = 0;
        hash_regular_files_in_dir(dir, &files_before, &xor_before, &sum_before);
        assert(files_before >= 3);

        rocaos_store_t* bad = NULL;
        int32_t rc = rocaos_open(dir, 2, 65536, 1, &bad);
        assert(rc == ROCAOS_ERR_CORRUPTION);
        assert(bad == NULL);
        assert(strlen(rocaos_last_error()) > 0);

        hash_regular_files_in_dir(dir, &files_after, &xor_after, &sum_after);
        assert(files_after == files_before);
        assert(xor_after == xor_before && sum_after == sum_before);
    }
}

static int count_wal_segments(const char* dir) {
    DIR* d = opendir(dir);
    assert(d != NULL);
    int n = 0;
    struct dirent* e;
    while ((e = readdir(d)) != NULL) {
        size_t len = strlen(e->d_name);
        if (len > 4 && strcmp(e->d_name + len - 4, ".wal") == 0) n++;
    }
    closedir(d);
    return n;
}

/* Wave 2.1: single-writer flock across fork(), 4 KiB WAL rollover and post-snapshot reclamation. */
static void test_writer_lock_and_rolling_wal(const char* base) {
    char dir[1024], snap[1100], hex[65];
    snprintf(dir, sizeof(dir), "%s_lock_wal", base);
    snprintf(snap, sizeof(snap), "%s/index.snap", dir);
    rocaos_store_t* st = NULL;
    rocaos_store_t* other = NULL;
    assert(rocaos_open(dir, 2, 0, 1, &st) == ROCAOS_OK);
    assert(rocaos_set_max_wal_segment_bytes(NULL, 4096) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_set_max_wal_segment_bytes(st, 4096) == ROCAOS_OK);
    for (int i = 0; i < 200; i++) {
        char body[32];
        int n = snprintf(body, sizeof(body), "wal blob %d", i);
        size_t len = 0;
        uint8_t* raw = frame_git_object("blob", (const uint8_t*)body, (size_t)n, &len);
        assert(rocaos_post_object_sha256(st, raw, len, hex) == ROCAOS_OK);
        free(raw);
    }
    assert(count_wal_segments(dir) >= 3);

    uint64_t before = store_fingerprint(dir);
    assert(rocaos_open(dir, 2, 0, 1, &other) == ROCAOS_ERR_LOCKED && other == NULL);
    assert(strstr(rocaos_last_error(), "locked") != NULL);
    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0) {
        rocaos_store_t* child = NULL;
        _exit(rocaos_open(dir, 2, 0, 1, &child) == ROCAOS_ERR_LOCKED ? 0 : 1);
    }
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(store_fingerprint(dir) == before);
    assert(rocaos_close(st, 0) == ROCAOS_OK);

    pid = fork(); /* the child exits while holding the lock */
    assert(pid >= 0);
    if (pid == 0) {
        rocaos_store_t* child = NULL;
        _exit(rocaos_open(dir, 2, 0, 1, &child) == ROCAOS_OK ? 0 : 1);
    }
    assert(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);

    assert(rocaos_open(dir, 2, 0, 1, &st) == ROCAOS_OK);
    assert(rocaos_write_snapshot(st) == ROCAOS_OK);
    assert(count_wal_segments(dir) == 1);
    assert(rocaos_close(st, 0) == ROCAOS_OK);
    FILE* f = fopen(snap, "r+b");
    assert(f != NULL);
    assert(fseek(f, 40, SEEK_SET) == 0);
    int c = fgetc(f);
    assert(fseek(f, 40, SEEK_SET) == 0);
    fputc(c ^ 0x40, f);
    assert(fclose(f) == 0);
    before = store_fingerprint(dir);
    assert(rocaos_open(dir, 2, 0, 1, &st) == ROCAOS_ERR_CORRUPTION && st == NULL);
    assert(store_fingerprint(dir) == before);
}

/* Wave 2.4: horizon GC on a `commit -> parent` chain while `rocaos_reader_t*` threads read. */
#define HZ_STEPS 60
#define HZ_DEPTH 4

typedef struct {
    const rocaos_reader_t* reader;
    char oids[HZ_DEPTH + 1][65];
} hz_reader_arg;

static void* hz_read_loop(void* p) {
    hz_reader_arg* a = (hz_reader_arg*)p;
    for (int round = 0; round < 200; ++round) {
        for (int i = 0; i <= HZ_DEPTH; ++i) {
            uint8_t* obj = NULL;
            size_t len = 0;
            int32_t kind = -1;
            assert(rocaos_reader_get_object_sha256(a->reader, a->oids[i], &obj, &len, &kind) == ROCAOS_OK);
            assert(kind == ROCAOS_OBJ_COMMIT && len > 0);
            rocaos_free_buffer(obj);
        }
    }
    return NULL;
}

static void test_commit_horizon(const char* base) {
    char dir[320];
    snprintf(dir, sizeof(dir), "%s_horizon", base);
    rocaos_store_t* store = NULL;
    assert(rocaos_open(dir, 1, 4096, 0, &store) == ROCAOS_OK);
    int32_t depth = -1, shallow = -1;
    assert(rocaos_set_commit_horizon(NULL, 1) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_get_commit_horizon(store, &depth, &shallow) == ROCAOS_OK && depth == 0 && shallow == 0);
    assert(rocaos_set_commit_horizon(store, -3) == ROCAOS_OK);
    assert(rocaos_get_commit_horizon(store, &depth, &shallow) == ROCAOS_OK && depth == 0 && shallow == 0);
    assert(rocaos_set_commit_horizon(store, HZ_DEPTH) == ROCAOS_OK);

    size_t raw_len = 0;
    uint8_t* raw = frame_git_object("tree", (const uint8_t*)"", 0, &raw_len);
    char tree[65];
    assert(rocaos_post_object_sha256(store, raw, raw_len, tree) == ROCAOS_OK);
    free(raw);

    static char commits[HZ_STEPS][65];
    pthread_t threads[2];
    hz_reader_arg arg;
    rocaos_reader_t* reader = NULL;
    for (int i = 0; i < HZ_STEPS; ++i) {
        char text[512], parent[80] = "";
        if (i > 0) snprintf(parent, sizeof(parent), "parent %s\n", commits[i - 1]);
        int len = snprintf(text, sizeof(text),
            "tree %s\n%sauthor A <a@b> 1735000000 +0000\ncommitter A <a@b> 1735000000 +0000\n\nstep %d\n",
            tree, parent, i);
        raw = frame_git_object("commit", (const uint8_t*)text, (size_t)len, &raw_len);
        assert(rocaos_post_object_sha256(store, raw, raw_len, commits[i]) == ROCAOS_OK);
        free(raw);
        assert(rocaos_cas_ref_sha256(store, "refs/heads/main", commits[i], NULL) == ROCAOS_OK);
        int32_t n = 0;
        assert(rocaos_advance_epoch(store) == ROCAOS_OK);
        assert(rocaos_gc_stage1(store, &n) == ROCAOS_OK);
        assert(rocaos_gc_stage2(store, &n) == ROCAOS_OK);
        if (i == HZ_STEPS / 2) {
            assert(rocaos_reader_open(store, &reader) == ROCAOS_OK);
            arg.reader = reader;
            for (int k = 0; k <= HZ_DEPTH; ++k) strcpy(arg.oids[k], commits[i - k]);
            for (int t = 0; t < 2; ++t) assert(pthread_create(&threads[t], NULL, hz_read_loop, &arg) == 0);
        }
        if (i % 16 == 15) {
            assert(rocaos_compact_segments(store, 0.6, NULL) == ROCAOS_OK);
            assert(rocaos_write_snapshot(store) == ROCAOS_OK);
        }
    }
    for (int t = 0; t < 2; ++t) assert(pthread_join(threads[t], NULL) == 0);
    rocaos_reader_close(reader);

    assert(rocaos_close(store, 1) == ROCAOS_OK);
    assert(rocaos_open(dir, 1, 4096, 1, &store) == ROCAOS_OK);
    assert(rocaos_get_commit_horizon(store, &depth, &shallow) == ROCAOS_OK);
    assert(depth == HZ_DEPTH && shallow == 1);
    for (int i = 0; i < HZ_STEPS; ++i) {
        /* The last dropped step is still inside its grace window (tombstoned); older ones are gone. */
        int32_t want = i >= HZ_STEPS - 1 - HZ_DEPTH ? ROCAOS_HEAD_LIVE
                     : i == HZ_STEPS - 2 - HZ_DEPTH ? ROCAOS_HEAD_TOMBSTONED
                     : ROCAOS_HEAD_MISSING;
        assert(rocaos_head_object_sha256(store, commits[i], 0) == want);
    }
    const char* roots[1] = { commits[HZ_STEPS - 1] };
    uint8_t* pack = NULL;
    size_t pack_len = 0;
    assert(rocaos_export_pack_v2(store, 0, roots, 1, &pack, &pack_len) == ROCAOS_OK);
    assert(pack_len > 32 && memcmp(pack, "PACK", 4) == 0);
    rocaos_free_buffer(pack);
    assert(rocaos_close(store, 0) == ROCAOS_OK);
}

/* Online scrub through both entry points, and a hot backup that reopens. */
static void test_scrub_and_backup(const char* base) {
    char dir[320], dst[320], slab[400], ids[64][65];
    snprintf(dir, sizeof(dir), "%s_scrub", base);
    snprintf(dst, sizeof(dst), "%s_scrub_backup", base);
    rocaos_store_t* store = NULL;
    assert(rocaos_open(dir, 2, 4096, 1, &store) == ROCAOS_OK);
    for (int i = 0; i < 64; ++i) {
        uint8_t body[200];
        memset(body, 'a' + i % 26, sizeof(body));
        body[0] = (uint8_t)i;
        size_t raw_len = 0;
        uint8_t* raw = frame_git_object("blob", body, sizeof(body), &raw_len);
        assert(rocaos_post_object_sha256(store, raw, raw_len, ids[i]) == ROCAOS_OK);
        free(raw);
    }
    rocaos_reader_t* reader = NULL;
    assert(rocaos_reader_open(store, &reader) == ROCAOS_OK);
    rocaos_scrub_report_t rep;
    assert(rocaos_reader_scrub(reader, &rep) == ROCAOS_OK);
    assert(rep.finding_count == 0 && rep.findings == NULL && rep.records_verified == 64);
    assert(rep.segments_checked > 1 && rep.ridx_checked == rep.segments_checked - 1);

    /* One bit in the payload of the first record. */
    snprintf(slab, sizeof(slab), "%s/pack_delta.000001.slab", dir);
    FILE* f = fopen(slab, "r+b");
    assert(f != NULL && fseek(f, 80, SEEK_SET) == 0);
    int c = fgetc(f);
    assert(fseek(f, 80, SEEK_SET) == 0 && fputc(c ^ 1, f) != EOF && fflush(f) == 0);
    for (int pass = 0; pass < 2; ++pass) {
        int32_t rc = pass == 0 ? rocaos_reader_scrub(reader, &rep) : rocaos_scrub_dir(dir, &rep);
        assert(rc == ROCAOS_ERR_CORRUPTION && rep.finding_count == 1);
        assert(rep.findings[0].seg_id == 1 && rep.findings[0].offset == 0);
        assert(strcmp(rep.findings[0].failure_kind, "record_checksum") == 0);
        assert(strcmp(rep.findings[0].oid_hex, ids[0]) == 0);
        rocaos_scrub_report_free(&rep);
        rocaos_scrub_report_free(&rep);
    }
    assert(fseek(f, 80, SEEK_SET) == 0 && fputc(c, f) != EOF && fclose(f) == 0);
    rocaos_reader_close(reader);

    rocaos_backup_stats_t stats;
    assert(rocaos_hot_backup(store, dst, &stats) == ROCAOS_OK);
    assert(stats.files_linked > 0 && stats.files_copied > 0 && stats.active_seg_id > 1);
    assert(rocaos_hot_backup(store, dst, NULL) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_close(store, 0) == ROCAOS_OK);
    assert(rocaos_scrub_dir(dst, &rep) == ROCAOS_OK && rep.records_verified == 64);
    assert(rocaos_open(dst, 2, 4096, 1, &store) == ROCAOS_OK);
    for (int i = 0; i < 64; ++i) {
        assert(rocaos_head_object_sha256(store, ids[i], 0) == ROCAOS_HEAD_LIVE);
    }
    assert(rocaos_close(store, 0) == ROCAOS_OK);
}

static void test_batch_and_pack(const char* base_dir) {
    char src_dir[512], dst_dir[512];
    snprintf(src_dir, sizeof(src_dir), "%s_batch_src", base_dir);
    snprintf(dst_dir, sizeof(dst_dir), "%s_batch_dst", base_dir);
    rocaos_store_t* src = NULL;
    rocaos_store_t* dst = NULL;
    assert(rocaos_open(src_dir, 2, 0, 1, &src) == ROCAOS_OK);
    assert(rocaos_open(dst_dir, 2, 0, 1, &dst) == ROCAOS_OK);

    /* A tree posted ahead of its blob is committed with it. */
    static const uint8_t blob[] = "blob 6\0hello\n";
    char blob_hex[41], tree_hex[41];
    assert(rocaos_post_object_sha1(dst, blob, sizeof(blob) - 1, blob_hex) == ROCAOS_OK);
    uint8_t tree[64] = "tree 29\000100644 f";
    size_t tree_len = 8 + 8 + 1;
    for (int i = 0; i < 20; i++) {
        unsigned byte = 0;
        assert(sscanf(blob_hex + 2 * i, "%2x", &byte) == 1);
        tree[tree_len++] = (uint8_t)byte;
    }
    assert(rocaos_post_object_sha1(src, tree, tree_len, tree_hex) == ROCAOS_ERR_CLOSURE);

    assert(rocaos_commit_batch(src) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_abort_batch(src) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_begin_batch(src) == ROCAOS_OK);
    assert(rocaos_begin_batch(src) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_post_object_sha1(src, tree, tree_len, tree_hex) == ROCAOS_OK);
    assert(rocaos_head_object_sha1(src, tree_hex, 0) == ROCAOS_HEAD_MISSING);
    assert(rocaos_commit_batch(src) == ROCAOS_ERR_CLOSURE);
    assert(rocaos_begin_batch(src) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(src, tree, tree_len, tree_hex) == ROCAOS_OK);
    assert(rocaos_abort_batch(src) == ROCAOS_OK);
    assert(rocaos_begin_batch(src) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(src, tree, tree_len, tree_hex) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(src, blob, sizeof(blob) - 1, blob_hex) == ROCAOS_OK);
    assert(rocaos_commit_batch(src) == ROCAOS_OK);
    assert(rocaos_head_object_sha1(src, tree_hex, 0) == ROCAOS_HEAD_LIVE);

    /* The exported closure ingests into a store that lacks the tree. */
    const char* roots[1] = { tree_hex };
    uint8_t* pack = NULL;
    size_t pack_len = 0;
    assert(rocaos_export_pack_v2(src, 1, roots, 1, &pack, &pack_len) == ROCAOS_OK);
    rocaos_pack_ingest_info_t info;
    pack[pack_len - 1] ^= 1;
    assert(rocaos_ingest_pack_sha1(dst, pack, pack_len, &info) == ROCAOS_ERR_CORRUPTION);
    assert(info.object_count == 0);
    assert(rocaos_head_object_sha1(dst, tree_hex, 0) == ROCAOS_HEAD_MISSING);
    pack[pack_len - 1] ^= 1;
    assert(rocaos_ingest_pack_sha1(dst, pack, pack_len, &info) == ROCAOS_OK);
    assert(info.object_count == 2 && info.tag_count == 0);
    assert(rocaos_head_object_sha1(dst, tree_hex, 0) == ROCAOS_HEAD_LIVE);
    assert(rocaos_ingest_pack_sha256(dst, pack, pack_len, NULL) == ROCAOS_ERR_CORRUPTION);
    assert(rocaos_ingest_pack_sha1(dst, NULL, 0, NULL) == ROCAOS_ERR_INVALID_ARG);
    rocaos_free_buffer(pack);

    /* Objects and refs of one batch; readers see the refs of their own moment. */
    rocaos_reader_t* before = NULL;
    static const uint8_t blob2[] = "blob 6\0world\n";
    char blob2_hex[41], got_hex[65];
    assert(rocaos_batch_cas_ref_sha1(dst, "refs/heads/main", tree_hex, "") == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_batch_ingest_pack_sha1(dst, blob2, sizeof(blob2), NULL) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_cas_ref_sha1(dst, "refs/heads/old", tree_hex, "") == ROCAOS_OK);
    assert(rocaos_reader_open(dst, &before) == ROCAOS_OK);
    assert(rocaos_begin_batch(dst) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(dst, blob2, sizeof(blob2) - 1, blob2_hex) == ROCAOS_OK);
    assert(rocaos_batch_cas_ref_sha1(dst, "refs/heads/main", blob2_hex, "") == ROCAOS_OK);
    assert(rocaos_batch_delete_ref_sha1(dst, "refs/heads/old", blob_hex) == ROCAOS_OK);
    assert(rocaos_commit_batch(dst) == ROCAOS_ERR_CAS_CONFLICT);
    assert(rocaos_head_object_sha1(dst, blob2_hex, 0) == ROCAOS_HEAD_MISSING);
    assert(rocaos_get_ref_sha1(dst, "refs/heads/main", got_hex) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_begin_batch(dst) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(dst, blob2, sizeof(blob2) - 1, blob2_hex) == ROCAOS_OK);
    assert(rocaos_batch_cas_ref_sha1(dst, "refs/heads/main", "junk", NULL) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_commit_batch(dst) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_head_object_sha1(dst, blob2_hex, 0) == ROCAOS_HEAD_MISSING);
    assert(rocaos_begin_batch(dst) == ROCAOS_OK);
    assert(rocaos_batch_delete_ref_sha256(dst, "refs/heads/none", NULL) == ROCAOS_OK);
    assert(rocaos_commit_batch(dst) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_begin_batch(dst) == ROCAOS_OK);
    assert(rocaos_post_object_sha1(dst, blob2, sizeof(blob2) - 1, blob2_hex) == ROCAOS_OK);
    assert(rocaos_batch_cas_ref_sha1(dst, "refs/heads/main", blob2_hex, "") == ROCAOS_OK);
    assert(rocaos_batch_delete_ref_sha1(dst, "refs/heads/old", tree_hex) == ROCAOS_OK);
    assert(rocaos_commit_batch(dst) == ROCAOS_OK);

    assert(rocaos_reader_get_ref_sha1(before, "refs/heads/old", got_hex) == ROCAOS_OK);
    assert(strcmp(got_hex, tree_hex) == 0);
    assert(rocaos_reader_get_ref_sha1(before, "refs/heads/main", got_hex) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_reader_get_ref_sha256(before, "refs/heads/old", got_hex) == ROCAOS_ERR_NOT_FOUND);
    rocaos_reader_close(before);

    rocaos_reader_t* after = NULL;
    assert(rocaos_reader_open(dst, &after) == ROCAOS_OK);
    rocaos_ref_list_t refs;
    assert(rocaos_reader_list_refs(after, &refs) == ROCAOS_OK);
    assert(refs.count == 1 && refs.refs[0].is_sha1 == 1);
    assert(strcmp(refs.refs[0].name, "refs/heads/main") == 0);
    assert(strcmp(refs.refs[0].target_hex, blob2_hex) == 0);
    rocaos_ref_list_free(&refs);

    /* The doctor runs on a reader while `dst` is open for writing. */
    rocaos_doctor_report_t doctor;
    assert(rocaos_reader_doctor(after, 1, &doctor) == ROCAOS_OK);
    assert(doctor.healthy && doctor.scrubbed && doctor.error_count == 0);
    assert(doctor.live_objects == 3 && doctor.would_tombstone == 2 && doctor.segment_count == 1);
    assert(doctor.segments[0].live_bytes > 0 && doctor.scrub.records_verified == 3);
    rocaos_doctor_report_free(&doctor);
    rocaos_doctor_report_free(&doctor);
    assert(rocaos_reader_doctor(after, 0, NULL) == ROCAOS_ERR_INVALID_ARG);
    rocaos_reader_close(after);

    /* A lock-free reader of the directory, while `dst` holds `rocaos.lock`. */
    rocaos_reader_t* unlocked = NULL;
    int32_t torn = -1;
    assert(rocaos_reader_open_dir(dst_dir, &unlocked, &torn) == ROCAOS_OK && torn == 0);
    assert(rocaos_reader_doctor(unlocked, 1, &doctor) == ROCAOS_OK);
    assert(doctor.healthy && doctor.live_objects == 3 && doctor.scrub.records_verified == 3);
    rocaos_doctor_report_free(&doctor);
    rocaos_reader_close(unlocked);
    assert(rocaos_reader_open_dir(NULL, &unlocked, NULL) == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_reader_open_dir("does-not-exist", &unlocked, NULL) == ROCAOS_ERR_IO);
    assert(unlocked == NULL);

    /* Closing drops an open batch. */
    assert(rocaos_begin_batch(dst) == ROCAOS_OK);
    assert(rocaos_close(dst, 0) == ROCAOS_OK);
    assert(rocaos_close(src, 0) == ROCAOS_OK);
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
    uint32_t roll_rng = 0x5eed1234u;
    for (int i = 0; i < 8; ++i) {
        uint8_t payload[1800];
        for (size_t j = 0; j < sizeof(payload); ++j) {
            /* Incompressible filler: preserve rollover/GC coverage independently of the codec. */
            roll_rng ^= roll_rng << 13;
            roll_rng ^= roll_rng >> 17;
            roll_rng ^= roll_rng << 5;
            payload[j] = (uint8_t)roll_rng;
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
        snprintf(wal_path, sizeof(wal_path), "%s/handles.000001.wal", dir_buf);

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

    char sha1_dir[320];
    snprintf(sha1_dir, sizeof(sha1_dir), "%s/sha1", dir_buf);
    test_sha1_abi(sha1_dir);
    test_object_compression(sha1_dir);
    test_historical_recipes(sha1_dir);

    char damaged_dir[320];
    snprintf(damaged_dir, sizeof(damaged_dir), "%s/damaged", dir_buf);
    test_snapshot_open_corrupt_read(damaged_dir);

    char active_corrupt_dir[320];
    snprintf(active_corrupt_dir, sizeof(active_corrupt_dir), "%s/active_corrupt", dir_buf);
    test_active_seg_last_pack_corrupt_with_later_wal(active_corrupt_dir);

    /* --- LtHash1024 Workspaces, O(1) Sub-Handle Mounts, 3-Way Merge, Checkpoint & Rateless IBLT --- */
    {
        char ws_dir[320];
        snprintf(ws_dir, sizeof(ws_dir), "%s/ws_ffi", dir_buf);
        mkdir(ws_dir, 0755);

        rocaos_store_t* ws_store = NULL;
        assert(rocaos_open(ws_dir, 2, 0, 1, &ws_store) == ROCAOS_OK && ws_store != NULL);

        const char* raw1 = "blob 5\0alpha";
        const char* raw2 = "blob 4\0beta";
        const char* raw3 = "blob 5\0gamma";
        char b1[65], b2[65], b3[65];
        assert(rocaos_post_object_sha256(ws_store, (const uint8_t*)raw1, 12, b1) == ROCAOS_OK);
        assert(rocaos_post_object_sha256(ws_store, (const uint8_t*)raw2, 11, b2) == ROCAOS_OK);
        assert(rocaos_post_object_sha256(ws_store, (const uint8_t*)raw3, 12, b3) == ROCAOS_OK);

        assert(rocaos_workspace_create(ws_store, "child_ds", 0) == ROCAOS_OK);
        assert(rocaos_workspace_put_leaf(ws_store, "child_ds", "shards/s0.bin", "100644", b1) == ROCAOS_OK);

        assert(rocaos_workspace_create(ws_store, "base_ws", 0) == ROCAOS_OK);
        assert(rocaos_workspace_put_leaf(ws_store, "base_ws", "README.md", "100644", b2) == ROCAOS_OK);
        assert(rocaos_workspace_mount(ws_store, "base_ws", "inputs/ds", "child_ds") == ROCAOS_OK);
        /* Shadowing rejection inside mounted prefix */
        assert(rocaos_workspace_put_leaf(ws_store, "base_ws", "inputs/ds/conflict.txt", "100644", b2) == ROCAOS_ERR_INVALID_ARG);

        /* Copy base_ws into br_a and br_b via identity 3-way merge, then make disjoint edits */
        char step_a[65], step_b[65], step_merged1[65], step_merged2[65];
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "base_ws", "base_ws", "br_a", step_a) == ROCAOS_OK);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "base_ws", "base_ws", "br_b", step_b) == ROCAOS_OK);
        assert(strcmp(step_a, step_b) == 0);

        assert(rocaos_workspace_move_mount(ws_store, "br_a", "inputs/ds", "cached/ds") == ROCAOS_OK);
        assert(rocaos_workspace_put_leaf(ws_store, "br_b", "src/main.c", "100644", b3) == ROCAOS_OK);

        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "br_a", "br_b", "merged_ab", step_merged1) == ROCAOS_OK);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "br_b", "br_a", "merged_ba", step_merged2) == ROCAOS_OK);
        assert(strcmp(step_merged1, step_merged2) == 0);

        /* In-place 3-way merge regressions: dst_id aliasing branch_a_id, branch_b_id, and base_id */
        char step_ip[65];
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "br_a", "br_a", "ip_a", step_ip) == ROCAOS_OK);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "ip_a", "br_b", "ip_a", step_ip) == ROCAOS_OK);
        assert(strcmp(step_ip, step_merged1) == 0);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "br_b", "br_b", "ip_b", step_ip) == ROCAOS_OK);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "br_a", "ip_b", "ip_b", step_ip) == ROCAOS_OK);
        assert(strcmp(step_ip, step_merged1) == 0);
        assert(rocaos_workspace_merge_3way(ws_store, "base_ws", "base_ws", "base_ws", "ip_base", step_ip) == ROCAOS_OK);
        assert(rocaos_workspace_merge_3way(ws_store, "ip_base", "br_a", "br_b", "ip_base", step_ip) == ROCAOS_OK);
        assert(strcmp(step_ip, step_merged1) == 0);

        /* Spliced checkpoint tree + pre-WAL namespace guard + lock-free snapshot reader verification */
        char root_tree[65];
        char wal_p[384];
        snprintf(wal_p, sizeof(wal_p), "%s/handles.000001.wal", ws_dir);
        struct stat st_wal_before, st_wal_after;
        assert(stat(wal_p, &st_wal_before) == 0);
        assert(rocaos_workspace_checkpoint_tree(ws_store, 1, "merged_ab", root_tree) == ROCAOS_ERR_INVALID_ARG);
        assert(stat(wal_p, &st_wal_after) == 0 && st_wal_before.st_size == st_wal_after.st_size);
        assert(rocaos_workspace_checkpoint_tree(ws_store, 0, "merged_ab", root_tree) == ROCAOS_OK);
        assert(strlen(root_tree) == 64);
        rocaos_reader_t* rdr = NULL;
        assert(rocaos_reader_open(ws_store, &rdr) == ROCAOS_OK && rdr != NULL);
        assert(rocaos_reader_head_object_sha256(rdr, root_tree) == ROCAOS_HEAD_LIVE);
        rocaos_reader_close(rdr);

        /* 1-RTT Rateless IBLT encode & reconcile br_a -> merged_ab, plus 0-byte & Byzantine tamper refusal */
        uint8_t* sketch_buf = NULL;
        size_t sketch_len = 0;
        assert(rocaos_workspace_iblt_encode(ws_store, "merged_ab", 24, &sketch_buf, &sketch_len) == ROCAOS_OK);
        assert(sketch_buf != NULL && sketch_len > 236);

        int32_t added = -1, removed = -1;
        assert(rocaos_workspace_iblt_reconcile(ws_store, "br_a", NULL, 16, 1, &added, &removed) == ROCAOS_ERR_INVALID_ARG);
        assert(rocaos_workspace_iblt_reconcile(ws_store, "br_a", sketch_buf, 0, 1, &added, &removed) == ROCAOS_ERR_CORRUPTION);

        /* Flip 1 bit in wire sketch -> ROCAOS_ERR_CORRUPTION with zero mutation to br_a */
        char br_a_before[65], br_a_after[65];
        assert(rocaos_workspace_step_id(ws_store, "br_a", br_a_before) == ROCAOS_OK);
        sketch_buf[20] ^= 0x01;
        assert(rocaos_workspace_iblt_reconcile(ws_store, "br_a", sketch_buf, sketch_len, 1, &added, &removed) == ROCAOS_ERR_CORRUPTION);
        assert(rocaos_workspace_step_id(ws_store, "br_a", br_a_after) == ROCAOS_OK);
        assert(strcmp(br_a_before, br_a_after) == 0);

        /* Restore bit and apply cleanly -> br_a matches merged_ab */
        sketch_buf[20] ^= 0x01;
        assert(rocaos_workspace_iblt_reconcile(ws_store, "br_a", sketch_buf, sketch_len, 1, &added, &removed) == ROCAOS_OK);
        assert(added == 1 && removed == 0);
        assert(rocaos_workspace_step_id(ws_store, "br_a", br_a_after) == ROCAOS_OK);
        assert(strcmp(br_a_after, step_merged1) == 0);
        rocaos_free_buffer(sketch_buf);

        /* Close with RIS1 v5 index.snap and verify reopen */
        assert(rocaos_close(ws_store, 1) == ROCAOS_OK);
        ws_store = NULL;
        assert(rocaos_open(ws_dir, 2, 0, 1, &ws_store) == ROCAOS_OK && ws_store != NULL);
        rocaos_recovery_info_t rinfo;
        assert(rocaos_get_recovery_info(ws_store, &rinfo) == ROCAOS_OK);
        assert(rinfo.used_index_snapshot == 1);
        char reopened_step[65];
        assert(rocaos_workspace_step_id(ws_store, "br_a", reopened_step) == ROCAOS_OK);
        assert(strcmp(reopened_step, step_merged1) == 0);
        assert(rocaos_workspace_unmount(ws_store, "br_a", "cached/ds") == ROCAOS_OK);
        assert(rocaos_workspace_delete_leaf(ws_store, "br_a", "src/main.c") == ROCAOS_OK);

        /* Phase 5 packet-plane C ABI: git delta, apply_delta_put, Pack v2 export, and rotary cells */
        const char* base_src = "fn compute(x: u64) -> u64 { x * 65537 + 1 }\nfn helper() -> u64 { 42 }\n";
        const char* edit_src = "fn compute(x: u64) -> u64 { x * 65537 + 83 }\nfn helper() -> u64 { 42 }\n";
        size_t base_raw_len = 0;
        uint8_t* base_raw = frame_git_object("blob", (const uint8_t*)base_src, strlen(base_src), &base_raw_len);
        char base_sha256[65], target_sha256[65];
        assert(rocaos_post_object_sha256(ws_store, base_raw, base_raw_len, base_sha256) == ROCAOS_OK);
        free(base_raw);

        uint8_t* delta_buf = NULL;
        size_t delta_len = 0;
        assert(rocaos_create_git_delta((const uint8_t*)base_src, strlen(base_src),
                                       (const uint8_t*)edit_src, strlen(edit_src),
                                       &delta_buf, &delta_len) == ROCAOS_OK);
        assert(delta_buf != NULL && delta_len >= 2);
        assert(rocaos_apply_delta_put(ws_store, 0, base_sha256, delta_buf, delta_len, target_sha256) == ROCAOS_OK);
        /* Missing base returns ROCAOS_ERR_CLOSURE; corrupt delta returns ROCAOS_ERR_CORRUPTION */
        char dummy_hex[65];
        assert(rocaos_apply_delta_put(ws_store, 0,
               "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
               delta_buf, delta_len, dummy_hex) == ROCAOS_ERR_CLOSURE);
        assert(rocaos_apply_delta_put(ws_store, 0, base_sha256, delta_buf, 1, dummy_hex) == ROCAOS_ERR_INVALID_ARG);
        delta_buf[0] ^= 0x7F;
        assert(rocaos_apply_delta_put(ws_store, 0, base_sha256, delta_buf, delta_len, dummy_hex) == ROCAOS_ERR_CORRUPTION);
        rocaos_free_buffer(delta_buf);

        uint8_t* got_edit = NULL;
        size_t got_edit_len = 0;
        int32_t got_edit_kind = -1;
        assert(rocaos_get_object_sha256(ws_store, target_sha256, &got_edit, &got_edit_len, &got_edit_kind) == ROCAOS_OK);
        assert(got_edit_kind == ROCAOS_OBJ_BLOB);
        size_t hdr_off = strlen((const char*)got_edit) + 1;
        assert(got_edit_len - hdr_off == strlen(edit_src));
        assert(memcmp(got_edit + hdr_off, edit_src, strlen(edit_src)) == 0);
        rocaos_free_buffer(got_edit);

        const char* pack_roots[1] = { target_sha256 };
        uint8_t* pack_buf = NULL;
        size_t pack_len = 0;
        assert(rocaos_export_pack_v2(ws_store, 0, pack_roots, 1, &pack_buf, &pack_len) == ROCAOS_OK);
        assert(pack_buf != NULL && pack_len > 32 && memcmp(pack_buf, "PACK", 4) == 0);
        rocaos_free_buffer(pack_buf);

        /* Rotary 64-byte cell encode, IPv6 counter-rotation, path currying, and unpack */
        uint8_t ip_a[16] = {0xfd, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15};
        uint8_t ip_b[16] = {0xfd, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 11, 22, 33, 44, 55};
        uint8_t path5[5] = {4, 12, 33, 7, 80};
        char cells[19 * 64];
        size_t cell_count = 0;
        const uint8_t msg[] = "phase5-rotary-c-abi-payload-check-over-multiple-cells-for-ip-rehome";
        assert(rocaos_cell_encode_commit(ROCAOS_VERB_PUT, 0, msg, sizeof(msg) - 1,
                                         ip_a, path5, 5, 0, cells, 19, &cell_count) == ROCAOS_OK);
        assert(cell_count == 3);
        char rehomed0[64], curried0[64];
        assert(rocaos_cell_rehome_ipv6(cells, ip_b, 3, rehomed0) == ROCAOS_OK);
        assert(rocaos_cell_curry_path(rehomed0, 2, 10, curried0) == ROCAOS_OK);
        memcpy(cells, curried0, 64);

        uint8_t out_verb = 255, out_flags = 255, out_ip[16], out_path[5];
        uint32_t out_acl = 99;
        uint8_t* out_pay = NULL;
        size_t out_pay_len = 0;
        assert(rocaos_cell_unpack_single(cells, cell_count, &out_verb, &out_acl,
                                         out_ip, out_path, &out_flags,
                                         &out_pay, &out_pay_len) == ROCAOS_OK);
        assert(out_verb == ROCAOS_VERB_PUT && out_flags == 3);
        assert(memcmp(out_ip, ip_b, 16) == 0);
        assert(out_path[2] == (uint8_t)((33 + 10) % 83));
        assert(out_pay_len == sizeof(msg) - 1 && memcmp(out_pay, msg, out_pay_len) == 0);
        rocaos_free_buffer(out_pay);

        assert(rocaos_close(ws_store, 0) == ROCAOS_OK);
    }

    test_writer_lock_and_rolling_wal(dir_buf);
    test_commit_horizon(dir_buf);
    test_scrub_and_backup(dir_buf);
    test_batch_and_pack(dir_buf);

    printf("  -> C FFI test_rocaos_c_ffi PASS (75-fn ABI: atomic write batches with multi-ref CAS, reader ref snapshots and doctor, Pack v2 ingestion, online scrub, hot backup, writer flock, rolling WAL, SHA-1/SHA-256, LtHash1024 workspaces/mounts/IBLT, Phase 5 rotary cells/deltas/Pack v2, rolling 4 KiB slabs, P1 gitlink GC, P2 closure, P5 revival, P8 CAS refs, RIS1 v6 index.snap reopen, commit horizon GC under reader threads, ROCAOS_ERR_CORRUPTION zero-mutation refusal).\n");
    return 0;
}

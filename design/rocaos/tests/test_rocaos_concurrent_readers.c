/* Concurrent `rocaos_reader_*` test. At most two threads are active at a time:
 *   phase 1: two threads read one shared reader;
 *   phase 2: one thread reads while the main thread writes, rolls segments, runs two-stage GC and
 *            compacts away the segments the reader's snapshot points into.
 * Then: the old reader after unlink and after `rocaos_close`, fresh readers, touches, and damage. */
#include <assert.h>
#include <dirent.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include "../include/rocaos.h"

#define KEPT 24
#define DOOMED 72

typedef struct {
    int sha1;
    char hex[65];
    uint8_t* raw;
    size_t len;
    int kind;
} obj_t;

static obj_t kept[2 * KEPT + 8], doomed[2 * DOOMED];
static int n_kept, n_doomed;
static atomic_int writer_done, reader_passes;

static uint32_t rng(uint32_t* s) {
    *s ^= *s << 13;
    *s ^= *s >> 17;
    *s ^= *s << 5;
    return *s;
}

static obj_t post(rocaos_store_t* st, int sha1, int kind, const uint8_t* body, size_t n) {
    static const char* names[] = {"blob", "tree", "commit"};
    obj_t o = {.sha1 = sha1, .kind = kind};
    o.raw = malloc(n + 64);
    int h = snprintf((char*)o.raw, 64, "%s %zu", names[kind], n) + 1;
    memcpy(o.raw + h, body, n);
    o.len = (size_t)h + n;
    int rc = sha1 ? rocaos_post_object_sha1(st, o.raw, o.len, o.hex)
                  : rocaos_post_object_sha256(st, o.raw, o.len, o.hex);
    if (rc != ROCAOS_OK) fprintf(stderr, "post %s: %s\n", names[kind], rocaos_last_error());
    assert(rc == ROCAOS_OK);
    return o;
}

/* Even seeds share most bytes (stored as deltas); odd seeds are incompressible. */
static obj_t post_blob(rocaos_store_t* st, int sha1, uint32_t seed) {
    uint8_t body[700];
    uint32_t s = seed % 2 ? seed * 2654435761u + 1 : 7u;
    for (size_t i = 0; i < sizeof(body); ++i) body[i] = (uint8_t)rng(&s);
    memcpy(body + 300, &seed, sizeof(seed));
    return post(st, sha1, ROCAOS_OBJ_BLOB, body, sizeof(body));
}

static void pin(rocaos_store_t* st, const obj_t* o, int i) {
    char ref[64];
    snprintf(ref, sizeof(ref), "refs/keep/%d", i);
    int rc = o->sha1 ? rocaos_cas_ref_sha1(st, ref, o->hex, NULL)
                     : rocaos_cas_ref_sha256(st, ref, o->hex, NULL);
    assert(rc == ROCAOS_OK);
}

static int head(const rocaos_reader_t* r, const obj_t* o) {
    return o->sha1 ? rocaos_reader_head_object_sha1(r, o->hex)
                   : rocaos_reader_head_object_sha256(r, o->hex);
}

static int get(const rocaos_reader_t* r, const obj_t* o, uint8_t** out, size_t* len, int32_t* kind) {
    return o->sha1 ? rocaos_reader_get_object_sha1(r, o->hex, out, len, kind)
                   : rocaos_reader_get_object_sha256(r, o->hex, out, len, kind);
}

static void expect_bytes(const rocaos_reader_t* r, const obj_t* o) {
    uint8_t* out = NULL;
    size_t len = 0;
    int32_t kind = -1;
    int rc = get(r, o, &out, &len, &kind);
    if (rc != ROCAOS_OK) {
        fprintf(stderr, "reader get %s -> %d (%s)\n", o->hex, rc, rocaos_reader_last_error(r));
        abort();
    }
    assert(len == o->len && kind == o->kind && memcmp(out, o->raw, len) == 0);
    assert(head(r, o) == ROCAOS_HEAD_LIVE);
    assert(rocaos_reader_last_error(r)[0] == '\0');
    rocaos_free_buffer(out);
}

static void read_all(const rocaos_reader_t* r) {
    for (int i = 0; i < n_kept; ++i) expect_bytes(r, &kept[i]);
    for (int i = 0; i < n_doomed; ++i) expect_bytes(r, &doomed[i]);
}

static void* read_fixed(void* arg) {
    for (int pass = 0; pass < 4; ++pass) read_all(arg);
    return NULL;
}

static void* read_until_done(void* arg) {
    int done;
    do {
        done = atomic_load(&writer_done);
        read_all(arg);
        atomic_fetch_add(&reader_passes, 1);
    } while (!done); /* one full pass always starts after the writer finished */
    return NULL;
}

/* Flips every payload and tag byte of `o`'s record in turn; each read must report corruption. */
static void check_damage(const char* dir, const rocaos_reader_t* r, const obj_t* o) {
    uint8_t id[32];
    size_t id_len = o->sha1 ? 20 : 32;
    for (size_t i = 0; i < id_len; ++i) {
        unsigned v;
        assert(sscanf(o->hex + 2 * i, "%2x", &v) == 1);
        id[i] = (uint8_t)v;
    }
    DIR* d = opendir(dir);
    assert(d);
    struct dirent* e;
    int found = 0;
    while (!found && (e = readdir(d))) {
        if (strncmp(e->d_name, "pack_delta.", 11) != 0) continue;
        char path[1024];
        snprintf(path, sizeof(path), "%s/%s", dir, e->d_name);
        FILE* f = fopen(path, "r+b");
        assert(f);
        static uint8_t buf[1 << 20];
        size_t n = fread(buf, 1, sizeof(buf), f);
        for (size_t at = 0; at + 93 <= n; ++at) {
            if (memcmp(buf + at, "RPK1", 4) != 0 || memcmp(buf + at + 13, id, id_len) != 0) continue;
            size_t pay = ((size_t)buf[at + 9] << 24) | ((size_t)buf[at + 10] << 16) |
                         ((size_t)buf[at + 11] << 8) | buf[at + 12];
            for (size_t k = at + 77; k < at + 77 + pay + 16; ++k) {
                uint8_t bad = buf[k] ^ 0x40;
                assert(fseek(f, (long)k, SEEK_SET) == 0 && fwrite(&bad, 1, 1, f) == 1 && fflush(f) == 0);
                uint8_t* out = (uint8_t*)1;
                size_t len = 1;
                assert(get(r, o, &out, &len, NULL) == ROCAOS_ERR_CORRUPTION);
                assert(out == NULL && len == 0 && rocaos_reader_last_error(r)[0] != '\0');
                assert(fseek(f, (long)k, SEEK_SET) == 0 && fwrite(&buf[k], 1, 1, f) == 1 && fflush(f) == 0);
            }
            found = 1;
            break;
        }
        fclose(f);
    }
    closedir(d);
    assert(found);
    expect_bytes(r, o);
}

int main(void) {
    char dir[] = "/tmp/rocaos_readers_XXXXXX";
    assert(mkdtemp(dir));
    rocaos_store_t* st = NULL;
    assert(rocaos_open(dir, 2, 4096, 1, &st) == ROCAOS_OK);

    uint32_t seed = 1;
    for (int sha1 = 0; sha1 < 2; ++sha1) {
        for (int i = 0; i < KEPT + DOOMED; ++i) {
            obj_t o = post_blob(st, sha1, seed++);
            if (i % 4 == 0 && i / 4 < KEPT) {
                pin(st, &o, n_kept);
                kept[n_kept++] = o;
            } else {
                doomed[n_doomed++] = o;
            }
        }
        uint8_t tree[128], commit[256];
        size_t t = (size_t)sprintf((char*)tree, "100644 file") + 1;
        size_t id_len = sha1 ? 20 : 32;
        for (size_t i = 0; i < id_len; ++i) {
            unsigned v;
            assert(sscanf(kept[n_kept - 1].hex + 2 * i, "%2x", &v) == 1);
            tree[t++] = (uint8_t)v;
        }
        kept[n_kept] = post(st, sha1, ROCAOS_OBJ_TREE, tree, t);
        int c = sprintf((char*)commit, "tree %s\nauthor a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nreaders\n", kept[n_kept].hex);
        n_kept++;
        kept[n_kept] = post(st, sha1, ROCAOS_OBJ_COMMIT, commit, (size_t)c);
        pin(st, &kept[n_kept], n_kept);
        n_kept++;
    }

    rocaos_reader_t* reader = NULL;
    assert(rocaos_reader_open(st, &reader) == ROCAOS_OK && reader);

    pthread_t a, b;
    assert(pthread_create(&a, NULL, read_fixed, reader) == 0);
    assert(pthread_create(&b, NULL, read_fixed, reader) == 0);
    assert(pthread_join(a, NULL) == 0 && pthread_join(b, NULL) == 0);

    /* Writer (this thread) against one reader. */
    assert(pthread_create(&a, NULL, read_until_done, reader) == 0);
    int32_t n = 0, reclaimed = 0;
    for (int i = 0; i < 40; ++i) {
        obj_t o = post_blob(st, i % 2, seed++);
        free(o.raw);
    }
    assert(rocaos_gc_stage1(st, &n) == ROCAOS_OK && n >= n_doomed);
    for (int i = 0; i < 4; ++i) assert(rocaos_advance_epoch(st) == ROCAOS_OK);
    assert(rocaos_gc_stage2(st, &reclaimed) == ROCAOS_OK && reclaimed >= n_doomed);
    rocaos_compaction_stats_t stats;
    assert(rocaos_compact_segments(st, 0.9, &stats) == ROCAOS_OK);
    assert(stats.segments_compacted > 0 && stats.records_evacuated > 0);
    for (int i = 0; i < 40; ++i) {
        obj_t o = post_blob(st, i % 2, seed++);
        free(o.raw);
    }
    char first[1024];
    snprintf(first, sizeof(first), "%s/pack_delta.000001.slab", dir);
    assert(access(first, F_OK) != 0); /* the reader's first segment is unlinked */
    atomic_store(&writer_done, 1);
    assert(pthread_join(a, NULL) == 0);
    assert(atomic_load(&reader_passes) >= 1);
    read_all(reader);

    /* A new reader sees the new state; the old one is still pinned to its own. */
    rocaos_reader_t* fresh = NULL;
    assert(rocaos_reader_open(st, &fresh) == ROCAOS_OK);
    for (int i = 0; i < n_kept; ++i) expect_bytes(fresh, &kept[i]);
    uint8_t* out = NULL;
    size_t len = 0;
    for (int i = 0; i < n_doomed; ++i) {
        assert(head(fresh, &doomed[i]) == ROCAOS_HEAD_MISSING);
        assert(get(fresh, &doomed[i], &out, &len, NULL) == ROCAOS_ERR_NOT_FOUND);
        assert(rocaos_reader_last_error(fresh)[0] != '\0');
        assert(rocaos_reader_last_error(reader)[0] == '\0');
    }
    assert(rocaos_reader_head_object_sha1(fresh, "zz") == ROCAOS_ERR_INVALID_ARG);
    assert(rocaos_reader_head_object_sha1(NULL, kept[0].hex) == ROCAOS_ERR_INVALID_ARG);
    check_damage(dir, fresh, &kept[0]);
    check_damage(dir, fresh, &kept[n_kept - 1]);
    rocaos_reader_close(fresh);

    /* Touches: of two tombstoned objects only the one a reader probed survives its first grace. */
    obj_t read_me = post_blob(st, 0, seed++), ignore_me = post_blob(st, 0, seed++);
    assert(rocaos_gc_stage1(st, &n) == ROCAOS_OK);
    assert(rocaos_advance_epoch(st) == ROCAOS_OK);
    rocaos_reader_t* toucher = NULL;
    assert(rocaos_reader_open(st, &toucher) == ROCAOS_OK);
    assert(head(toucher, &read_me) == ROCAOS_HEAD_TOMBSTONED);
    assert(get(toucher, &read_me, &out, &len, NULL) == ROCAOS_ERR_NOT_FOUND);
    assert(rocaos_reader_apply_touches(st, toucher) == ROCAOS_OK);
    rocaos_reader_close(toucher);
    assert(rocaos_advance_epoch(st) == ROCAOS_OK);
    assert(rocaos_gc_stage2(st, &reclaimed) == ROCAOS_OK);
    assert(rocaos_head_object_sha256(st, read_me.hex, 0) == ROCAOS_HEAD_TOMBSTONED);
    assert(rocaos_head_object_sha256(st, ignore_me.hex, 0) == ROCAOS_HEAD_MISSING);
    free(read_me.raw);
    free(ignore_me.raw);

    assert(rocaos_close(st, 1) == ROCAOS_OK);
    read_all(reader); /* readers outlive the store */
    rocaos_reader_close(reader);
    rocaos_reader_close(NULL);

    for (int i = 0; i < n_kept; ++i) free(kept[i].raw);
    for (int i = 0; i < n_doomed; ++i) free(doomed[i].raw);
    char cmd[1100];
    snprintf(cmd, sizeof(cmd), "rm -rf '%s'", dir);
    assert(system(cmd) == 0);
    puts("  -> C concurrent readers PASS (2 parallel readers, reader vs writer + GC + compaction, "
         "corruption, touches).");
    return 0;
}

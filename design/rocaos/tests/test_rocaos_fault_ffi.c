/* C ABI mapping of the four failure points after a batch's WAL commit. Link against a
 * `librocaos.a` built with `-d:rocaosFaultInjection`; run with an empty scratch directory. */

#include <assert.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#include "../include/rocaos.h"

/* Test builds only; the values of `FaultPoint` in `src/rocaos_disk.nim`. */
int32_t rocaos_test_inject_fault(rocaos_store_t* store, int32_t point);
enum { FAULT_APPLY = 1, FAULT_RIDX_SEAL, FAULT_SYNC, FAULT_SNAPSHOT };

#define CHECK(cond) do { if (!(cond)) { \
    fprintf(stderr, "%s:%d: %s failed (%s)\n", __FILE__, __LINE__, #cond, rocaos_last_error()); \
    return 1; } } while (0)

/* Two blobs that do not fit one 1 KiB segment together, so that the batch rolls. */
static size_t make_blob(char* out, int seed) {
    int head = sprintf(out, "blob 900") + 1;
    unsigned x = (unsigned)seed * 2654435761u + 1u;
    for (int i = 0; i < 900; ++i) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5;
        out[head + i] = (char)(x & 0xff);
    }
    return (size_t)head + 900;
}

int main(int argc, char** argv) {
    CHECK(argc == 2);
    for (int point = FAULT_APPLY; point <= FAULT_SNAPSHOT; ++point) {
        char dir[512], snap[600], obj[1024], ids[2][65];
        snprintf(dir, sizeof(dir), "%s/fault%d", argv[1], point);
        snprintf(snap, sizeof(snap), "%s/index.snap", dir);
        rocaos_store_t* store = NULL;
        CHECK(rocaos_open(dir, 2, 1024, 0, &store) == ROCAOS_OK);
        CHECK(rocaos_begin_batch(store) == ROCAOS_OK);
        for (int i = 0; i < 2; ++i) {
            size_t len = make_blob(obj, 10 * point + i);
            CHECK(rocaos_post_object_sha256(store, (const uint8_t*)obj, len, ids[i]) == ROCAOS_OK);
        }
        CHECK(rocaos_test_inject_fault(store, point) == ROCAOS_OK);
        int32_t want = point == FAULT_APPLY ? ROCAOS_ERR_POISONED : ROCAOS_ERR_POST_COMMIT;
        CHECK(rocaos_commit_batch(store) == want);
        CHECK(strstr(rocaos_last_error(), "committed") != NULL);
        if (point == FAULT_APPLY) {
            rocaos_reader_t* reader = NULL;
            CHECK(rocaos_head_object_sha256(store, ids[0], 0) == ROCAOS_ERR_POISONED);
            CHECK(rocaos_sync(store) == ROCAOS_ERR_POISONED);
            CHECK(rocaos_write_snapshot(store) == ROCAOS_ERR_POISONED);
            CHECK(rocaos_begin_batch(store) == ROCAOS_ERR_POISONED);
            CHECK(rocaos_reader_open(store, &reader) == ROCAOS_ERR_POISONED && reader == NULL);
            CHECK(rocaos_close(store, 1) == ROCAOS_OK);
            CHECK(access(snap, F_OK) != 0);
        } else {
            CHECK(rocaos_head_object_sha256(store, ids[1], 0) == ROCAOS_HEAD_LIVE);
            CHECK(rocaos_sync(store) == ROCAOS_OK);
            CHECK(rocaos_close(store, 0) == ROCAOS_OK);
        }
        CHECK(rocaos_open(dir, 2, 1024, 0, &store) == ROCAOS_OK);
        for (int i = 0; i < 2; ++i)
            CHECK(rocaos_head_object_sha256(store, ids[i], 0) == ROCAOS_HEAD_LIVE);
        CHECK(rocaos_close(store, 0) == ROCAOS_OK);
    }
    puts("  -> test_rocaos_fault_ffi PASS");
    return 0;
}

//! Raw bindings to `include/rocaos.h`; see that header for the contracts. The safe API is `rocaos`.
#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_void};

pub const ROCAOS_OK: i32 = 0;
pub const ROCAOS_ERR_INVALID_ARG: i32 = -1;
pub const ROCAOS_ERR_NOT_FOUND: i32 = -2;
pub const ROCAOS_ERR_CLOSURE: i32 = -3;
pub const ROCAOS_ERR_CAS_CONFLICT: i32 = -4;
pub const ROCAOS_ERR_IO: i32 = -5;
pub const ROCAOS_ERR_CORRUPTION: i32 = -6;
pub const ROCAOS_ERR_LOCKED: i32 = -7;
pub const ROCAOS_ERR_POST_COMMIT: i32 = -8;
pub const ROCAOS_ERR_POISONED: i32 = -9;
pub const ROCAOS_HEAD_MISSING: i32 = 0;
pub const ROCAOS_HEAD_LIVE: i32 = 1;
pub const ROCAOS_HEAD_TOMBSTONED: i32 = 2;
pub const ROCAOS_OBJ_BLOB: i32 = 0;
pub const ROCAOS_OBJ_TREE: i32 = 1;
pub const ROCAOS_OBJ_COMMIT: i32 = 2;

pub const ROCAOS_VERB_PUT: u8 = 0;
pub const ROCAOS_VERB_GET: u8 = 1;
pub const ROCAOS_VERB_CURRY: u8 = 2;
pub const ROCAOS_VERB_MOUNT: u8 = 3;
pub const ROCAOS_VERB_EXEC: u8 = 4;
pub const ROCAOS_VERB_SEAL: u8 = 5;
pub const ROCAOS_VERB_DELETE: u8 = 6;
pub const ROCAOS_VERB_MERGE: u8 = 7;
pub const ROCAOS_VERB_GRANT: u8 = 8;
pub const ROCAOS_VERB_DELTA_PUT: u8 = 9;

#[repr(C)]
pub struct rocaos_store_t {
    _private: [u8; 0],
}

#[repr(C)]
pub struct rocaos_reader_t {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_compaction_stats_t {
    pub segments_evaluated: i32,
    pub segments_compacted: i32,
    pub records_evacuated: i32,
    pub bytes_copied_forward: i64,
    pub bytes_reclaimed_on_disk: i64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_recovery_info_t {
    pub had_truncation: i32,
    pub used_index_snapshot: i32,
    pub snapshot_fallback_used: i32,
    pub active_seg_id: u32,
    pub active_segment_count: i32,
    pub wal_records_replayed: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_pack_ingest_info_t {
    pub object_count: i32,
    pub tag_count: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_tree_leaf_t {
    pub path: *const c_char,
    pub mode: *const c_char,
    pub oid_hex: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_scrub_finding_t {
    pub seg_id: u32,
    pub reserved: u32,
    pub offset: u64,
    pub oid_hex: [c_char; 72],
    pub failure_kind: [c_char; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_scrub_report_t {
    pub segments_checked: u64,
    pub ridx_checked: u64,
    pub records_verified: u64,
    pub cells_verified: u64,
    pub finding_count: u64,
    pub findings: *mut rocaos_scrub_finding_t,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_ref_t {
    pub name: *const c_char,
    pub target_hex: [c_char; 65],
    pub is_sha1: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_ref_list_t {
    pub count: u64,
    pub refs: *mut rocaos_ref_t,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_doctor_segment_t {
    pub seg_id: u32,
    pub cold: i32,
    pub bytes: u64,
    pub live_bytes: u64,
    pub tombstoned_bytes: u64,
    pub dead_bytes: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_doctor_report_t {
    pub live_objects: u64,
    pub tombstoned_objects: u64,
    pub reclaimed_objects: u64,
    pub cold_tier_objects: u64,
    pub wal_segments: u64,
    pub wal_tail_frames: u64,
    pub wal_bytes: u64,
    pub cells_bytes: u64,
    pub cells_allocated_bytes: u64,
    pub cells_reclaimable_bytes: u64,
    pub commit_horizon: u64,
    pub would_tombstone: u64,
    pub tombstoned_unreachable: u64,
    pub segments_compactable: u64,
    pub reclaimable_bytes: u64,
    pub index_snapshot: i32,
    pub shallow: i32,
    pub scrubbed: i32,
    pub healthy: i32,
    pub segment_count: u64,
    pub segments: *mut rocaos_doctor_segment_t,
    pub scrub: rocaos_scrub_report_t,
    pub error_count: u64,
    pub errors: *mut *mut c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct rocaos_backup_stats_t {
    pub files_linked: u32,
    pub files_copied: u32,
    pub bytes_linked: u64,
    pub bytes_copied: u64,
    pub active_seg_id: u32,
    pub reserved: u32,
    pub active_seg_bytes: u64,
    pub cells_count: u64,
}

extern "C" {
    pub fn rocaos_reader_scrub(reader: *const rocaos_reader_t, out_report: *mut rocaos_scrub_report_t) -> i32;
    pub fn rocaos_scrub_dir(dir_path: *const c_char, out_report: *mut rocaos_scrub_report_t) -> i32;
    pub fn rocaos_scrub_report_free(report: *mut rocaos_scrub_report_t);
    pub fn rocaos_hot_backup(store: *mut rocaos_store_t, dst_dir: *const c_char, out_stats: *mut rocaos_backup_stats_t) -> i32;
    pub fn rocaos_open(dir_path: *const c_char, grace_epochs: i32, max_segment_bytes: i64, sync_every_commit: i32, out_store: *mut *mut rocaos_store_t) -> i32;
    pub fn rocaos_set_max_wal_segment_bytes(store: *mut rocaos_store_t, max_bytes: i64) -> i32;
    pub fn rocaos_close(store: *mut rocaos_store_t, write_snapshot: i32) -> i32;
    pub fn rocaos_sync(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_write_snapshot(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_begin_batch(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_commit_batch(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_abort_batch(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_ingest_pack_sha1(store: *mut rocaos_store_t, pack: *const u8, pack_len: usize, out_info: *mut rocaos_pack_ingest_info_t) -> i32;
    pub fn rocaos_ingest_pack_sha256(store: *mut rocaos_store_t, pack: *const u8, pack_len: usize, out_info: *mut rocaos_pack_ingest_info_t) -> i32;
    pub fn rocaos_post_object_sha256(store: *mut rocaos_store_t, raw_git_obj: *const u8, raw_len: usize, out_hex64: *mut c_char) -> i32;
    pub fn rocaos_head_object_sha256(store: *mut rocaos_store_t, hex64: *const c_char, count_touch: i32) -> i32;
    pub fn rocaos_get_object_sha256(store: *mut rocaos_store_t, hex64: *const c_char, out_raw_git_obj: *mut *mut u8, out_raw_len: *mut usize, out_obj_kind: *mut i32) -> i32;
    pub fn rocaos_free_buffer(buf: *mut c_void);
    pub fn rocaos_cas_ref_sha256(store: *mut rocaos_store_t, ref_name: *const c_char, target_hex64: *const c_char, expected_old_hex64: *const c_char) -> i32;
    pub fn rocaos_delete_ref_sha256(store: *mut rocaos_store_t, ref_name: *const c_char, expected_old_hex64: *const c_char) -> i32;
    pub fn rocaos_get_ref_sha256(store: *mut rocaos_store_t, ref_name: *const c_char, out_hex64: *mut c_char) -> i32;
    pub fn rocaos_post_object_sha1(store: *mut rocaos_store_t, raw_git_obj: *const u8, raw_len: usize, out_hex40: *mut c_char) -> i32;
    pub fn rocaos_head_object_sha1(store: *mut rocaos_store_t, hex40: *const c_char, count_touch: i32) -> i32;
    pub fn rocaos_get_object_sha1(store: *mut rocaos_store_t, hex40: *const c_char, out_raw_git_obj: *mut *mut u8, out_raw_len: *mut usize, out_obj_kind: *mut i32) -> i32;
    pub fn rocaos_cas_ref_sha1(store: *mut rocaos_store_t, ref_name: *const c_char, target_hex40: *const c_char, expected_old_hex40: *const c_char) -> i32;
    pub fn rocaos_delete_ref_sha1(store: *mut rocaos_store_t, ref_name: *const c_char, expected_old_hex40: *const c_char) -> i32;
    pub fn rocaos_get_ref_sha1(store: *mut rocaos_store_t, ref_name: *const c_char, out_hex40: *mut c_char) -> i32;
    pub fn rocaos_checkpoint_tree(store: *mut rocaos_store_t, sha1: i32, leaves: *const rocaos_tree_leaf_t, leaf_count: usize, out_hex: *mut c_char) -> i32;
    pub fn rocaos_set_commit_horizon(store: *mut rocaos_store_t, max_parent_depth: i32) -> i32;
    pub fn rocaos_get_commit_horizon(store: *mut rocaos_store_t, out_depth: *mut i32, out_shallow: *mut i32) -> i32;
    pub fn rocaos_advance_epoch(store: *mut rocaos_store_t) -> i32;
    pub fn rocaos_gc_stage1(store: *mut rocaos_store_t, out_tombstoned: *mut i32) -> i32;
    pub fn rocaos_gc_stage2(store: *mut rocaos_store_t, out_reclaimed: *mut i32) -> i32;
    pub fn rocaos_compact_segments(store: *mut rocaos_store_t, max_live_ratio: f64, out_stats: *mut rocaos_compaction_stats_t) -> i32;
    pub fn rocaos_get_recovery_info(store: *mut rocaos_store_t, out_info: *mut rocaos_recovery_info_t) -> i32;
    pub fn rocaos_last_error() -> *const c_char;
    pub fn rocaos_reader_open(store: *mut rocaos_store_t, out_reader: *mut *mut rocaos_reader_t) -> i32;
    pub fn rocaos_reader_close(reader: *mut rocaos_reader_t);
    pub fn rocaos_reader_head_object_sha1(reader: *const rocaos_reader_t, hex40: *const c_char) -> i32;
    pub fn rocaos_reader_head_object_sha256(reader: *const rocaos_reader_t, hex64: *const c_char) -> i32;
    pub fn rocaos_reader_get_object_sha1(reader: *const rocaos_reader_t, hex40: *const c_char, out_raw_git_obj: *mut *mut u8, out_raw_len: *mut usize, out_obj_kind: *mut i32) -> i32;
    pub fn rocaos_reader_get_object_sha256(reader: *const rocaos_reader_t, hex64: *const c_char, out_raw_git_obj: *mut *mut u8, out_raw_len: *mut usize, out_obj_kind: *mut i32) -> i32;
    pub fn rocaos_reader_last_error(reader: *const rocaos_reader_t) -> *const c_char;
    pub fn rocaos_reader_apply_touches(store: *mut rocaos_store_t, reader: *mut rocaos_reader_t) -> i32;
    pub fn rocaos_batch_cas_ref_sha1(store: *mut rocaos_store_t, ref_name: *const c_char, target_hex40: *const c_char, expected_old_hex40: *const c_char) -> i32;
    pub fn rocaos_batch_delete_ref_sha1(store: *mut rocaos_store_t, ref_name: *const c_char, expected_old_hex40: *const c_char) -> i32;
    pub fn rocaos_batch_ingest_pack_sha1(store: *mut rocaos_store_t, pack: *const u8, pack_len: usize, out_info: *mut rocaos_pack_ingest_info_t) -> i32;
    pub fn rocaos_reader_get_ref_sha1(reader: *const rocaos_reader_t, ref_name: *const c_char, out_hex40: *mut c_char) -> i32;
    pub fn rocaos_batch_cas_ref_sha256(store: *mut rocaos_store_t, ref_name: *const c_char, target_hex64: *const c_char, expected_old_hex64: *const c_char) -> i32;
    pub fn rocaos_batch_delete_ref_sha256(store: *mut rocaos_store_t, ref_name: *const c_char, expected_old_hex64: *const c_char) -> i32;
    pub fn rocaos_batch_ingest_pack_sha256(store: *mut rocaos_store_t, pack: *const u8, pack_len: usize, out_info: *mut rocaos_pack_ingest_info_t) -> i32;
    pub fn rocaos_reader_get_ref_sha256(reader: *const rocaos_reader_t, ref_name: *const c_char, out_hex64: *mut c_char) -> i32;
    pub fn rocaos_reader_list_refs(reader: *const rocaos_reader_t, out_list: *mut rocaos_ref_list_t) -> i32;
    pub fn rocaos_ref_list_free(list: *mut rocaos_ref_list_t);
    pub fn rocaos_reader_open_dir(dir_path: *const c_char, out_reader: *mut *mut rocaos_reader_t, out_torn_tail: *mut i32) -> i32;
    pub fn rocaos_reader_doctor(reader: *const rocaos_reader_t, full_scrub: i32, out_report: *mut rocaos_doctor_report_t) -> i32;
    pub fn rocaos_doctor_report_free(report: *mut rocaos_doctor_report_t);
    pub fn rocaos_workspace_create(store: *mut rocaos_store_t, workspace_id: *const c_char, sha1: i32) -> i32;
    pub fn rocaos_workspace_put_leaf(store: *mut rocaos_store_t, workspace_id: *const c_char, path: *const c_char, mode: *const c_char, oid_hex: *const c_char) -> i32;
    pub fn rocaos_workspace_delete_leaf(store: *mut rocaos_store_t, workspace_id: *const c_char, path: *const c_char) -> i32;
    pub fn rocaos_workspace_mount(store: *mut rocaos_store_t, parent_workspace_id: *const c_char, prefix: *const c_char, child_workspace_id: *const c_char) -> i32;
    pub fn rocaos_workspace_unmount(store: *mut rocaos_store_t, parent_workspace_id: *const c_char, prefix: *const c_char) -> i32;
    pub fn rocaos_workspace_move_mount(store: *mut rocaos_store_t, parent_workspace_id: *const c_char, old_prefix: *const c_char, new_prefix: *const c_char) -> i32;
    pub fn rocaos_workspace_step_id(store: *mut rocaos_store_t, workspace_id: *const c_char, out_step_hex64: *mut c_char) -> i32;
    pub fn rocaos_workspace_merge_3way(store: *mut rocaos_store_t, base_id: *const c_char, branch_a_id: *const c_char, branch_b_id: *const c_char, dst_id: *const c_char, out_step_hex64: *mut c_char) -> i32;
    pub fn rocaos_workspace_checkpoint_tree(store: *mut rocaos_store_t, sha1: i32, workspace_id: *const c_char, out_root_hex: *mut c_char) -> i32;
    pub fn rocaos_workspace_iblt_encode(store: *mut rocaos_store_t, workspace_id: *const c_char, bucket_count: usize, out_sketch_buf: *mut *mut u8, out_sketch_len: *mut usize) -> i32;
    pub fn rocaos_workspace_iblt_reconcile(store: *mut rocaos_store_t, local_workspace_id: *const c_char, remote_sketch_buf: *const u8, remote_sketch_len: usize, apply_to_local: i32, out_added_count: *mut i32, out_removed_count: *mut i32) -> i32;
    pub fn rocaos_create_git_delta(base_buf: *const u8, base_len: usize, target_buf: *const u8, target_len: usize, out_delta_buf: *mut *mut u8, out_delta_len: *mut usize) -> i32;
    pub fn rocaos_apply_delta_put(store: *mut rocaos_store_t, sha1: i32, base_oid_hex: *const c_char, delta_buf: *const u8, delta_len: usize, out_target_hex: *mut c_char) -> i32;
    pub fn rocaos_export_pack_v2(store: *mut rocaos_store_t, sha1: i32, root_oids_hex: *const *const c_char, root_count: usize, out_pack_buf: *mut *mut u8, out_pack_len: *mut usize) -> i32;
    pub fn rocaos_cell_encode_commit(verb: u8, reader_acl: u32, payload: *const u8, payload_len: usize, ipv6: *const u8, arg_path: *const u8, route_flags: u8, prefer_arg_tree_inline: i32, out_cells_buf: *mut c_char, max_cells: usize, out_cell_count: *mut usize) -> i32;
    pub fn rocaos_cell_rehome_ipv6(in_cell: *const c_char, new_ipv6: *const u8, new_route_flags: u8, out_cell: *mut c_char) -> i32;
    pub fn rocaos_cell_curry_path(in_cell: *const c_char, mount_level: i32, shift_offset: i32, out_cell: *mut c_char) -> i32;
    pub fn rocaos_cell_unpack_single(cells_buf: *const c_char, cell_count: usize, out_verb: *mut u8, out_reader_acl: *mut u32, out_ipv6: *mut u8, out_arg_path: *mut u8, out_route_flags: *mut u8, out_payload_buf: *mut *mut u8, out_payload_len: *mut usize) -> i32;
}

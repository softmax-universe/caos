//! Dispatch between the `*_sha1` and `*_sha256` halves of the C ABI.

use std::{ffi::c_char, fmt, hash::Hash, str::FromStr};

use rocaos_sys as sys;

use crate::{RocaosError, Sha1Oid, Sha256Oid};

type Get<H> = unsafe extern "C" fn(H, *const c_char, *mut *mut u8, *mut usize, *mut i32) -> i32;
type Ref2 = unsafe extern "C" fn(*mut sys::rocaos_store_t, *const c_char, *const c_char) -> i32;

mod private {
    pub trait Sealed {}
}

pub struct Abi {
    pub(crate) sha1: i32,
    pub(crate) post:
        unsafe extern "C" fn(*mut sys::rocaos_store_t, *const u8, usize, *mut c_char) -> i32,
    pub(crate) head: unsafe extern "C" fn(*mut sys::rocaos_store_t, *const c_char, i32) -> i32,
    pub(crate) get: Get<*mut sys::rocaos_store_t>,
    pub(crate) reader_head:
        unsafe extern "C" fn(*const sys::rocaos_reader_t, *const c_char) -> i32,
    pub(crate) reader_get: Get<*const sys::rocaos_reader_t>,
    pub(crate) cas_ref: unsafe extern "C" fn(
        *mut sys::rocaos_store_t,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> i32,
    pub(crate) delete_ref: Ref2,
    pub(crate) get_ref:
        unsafe extern "C" fn(*mut sys::rocaos_store_t, *const c_char, *mut c_char) -> i32,
    pub(crate) batch_cas_ref: unsafe extern "C" fn(
        *mut sys::rocaos_store_t,
        *const c_char,
        *const c_char,
        *const c_char,
    ) -> i32,
    pub(crate) batch_delete_ref: Ref2,
    pub(crate) reader_get_ref:
        unsafe extern "C" fn(*const sys::rocaos_reader_t, *const c_char, *mut c_char) -> i32,
}

/// An object id namespace: [`Sha1Oid`] or [`Sha256Oid`]. The two never see each other.
pub trait ObjectId:
    private::Sealed + Copy + Eq + Hash + fmt::Display + FromStr<Err = RocaosError>
{
    #[doc(hidden)]
    const ABI: Abi;
}

macro_rules! object_id {
    ($t:ty, $sha1:expr, $post:ident, $head:ident, $get:ident, $rhead:ident, $rget:ident,
     $cas:ident, $del:ident, $gref:ident, $bcas:ident, $bdel:ident, $rref:ident) => {
        impl private::Sealed for $t {}
        impl ObjectId for $t {
            const ABI: Abi = Abi {
                sha1: $sha1,
                post: sys::$post,
                head: sys::$head,
                get: sys::$get,
                reader_head: sys::$rhead,
                reader_get: sys::$rget,
                cas_ref: sys::$cas,
                delete_ref: sys::$del,
                get_ref: sys::$gref,
                batch_cas_ref: sys::$bcas,
                batch_delete_ref: sys::$bdel,
                reader_get_ref: sys::$rref,
            };
        }
    };
}

object_id!(
    Sha1Oid, 1, rocaos_post_object_sha1, rocaos_head_object_sha1, rocaos_get_object_sha1,
    rocaos_reader_head_object_sha1, rocaos_reader_get_object_sha1, rocaos_cas_ref_sha1,
    rocaos_delete_ref_sha1, rocaos_get_ref_sha1,
    rocaos_batch_cas_ref_sha1, rocaos_batch_delete_ref_sha1, rocaos_reader_get_ref_sha1
);
object_id!(
    Sha256Oid, 0, rocaos_post_object_sha256, rocaos_head_object_sha256, rocaos_get_object_sha256,
    rocaos_reader_head_object_sha256, rocaos_reader_get_object_sha256, rocaos_cas_ref_sha256,
    rocaos_delete_ref_sha256, rocaos_get_ref_sha256,
    rocaos_batch_cas_ref_sha256, rocaos_batch_delete_ref_sha256, rocaos_reader_get_ref_sha256
);

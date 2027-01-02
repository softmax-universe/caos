//! `rocaos sync`: the working directory side ([`tree`], [`iblt`]) and the request protocol that a
//! local store, `POST /sync` of `rocaos serve` and its UDP port answer ([`rpc`]).

pub mod iblt;
pub mod rpc;
pub mod tree;

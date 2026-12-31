//! Worker-side Phase 5 `1,280 B` Deictic IPv6 + `Fermat-65537` `Cornet` Rotary Packet Plane
//! uploader for `caos put`.
//!
//! When `caos runner` receives a Phase 5 `"packet_plane"` grant lease from `caosd`, it records
//! `/cas/.packet_plane.json`. Subsequent `caos put <src> <dst>` calls inside `/worker` (such as
//! unmodified `vulcan/forge`'s `caos_worker.sh`: `caos put "$work" "$cas/newtree"` and
//! `caos put "$tmp/result" "$cas/out"`) stream workspace leaf diffs (`uvPut`, `uvDeltaPut`,
//! `uvDelete`), chunked large blobs (`uvCurry`), boundary `LtHash1024` workspace tree checkpoints
//! (`uvSeal`), and result trees (`uvMount`) over unfragmented `64 + 64 * K` (`128..=1,280 B`)
//! IPv6 UDP datagrams directly into `caosd`'s `RoCAOS` rolling slabs — with `0` HTTP `POST /object/`
//! calls and `0` interior workspace Git trees sent over the wire!

use std::collections::BTreeMap;
use std::net::{SocketAddr, UdpSocket};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use caos_rocaos_packet::{
    rocaos::Sha1Oid,
    rocaos_packet::{
        CinvVaultState, HoroCoordFd00, PacketPlaneRunner, Phase5Datagram, IPV6_MIN_MTU_BYTES,
        T2_ROOT_SENTINEL,
    },
};

use crate::{hash_bytes, hash_path, write_placeholder, Body, Hashed};

pub const PACKET_STATE_FILE: &str = ".packet_plane.json";

struct ClientSession {
    state_path: PathBuf,
    raw_state: serde_json::Value,
    runner: PacketPlaneRunner,
    socket: UdpSocket,
    server_addr: SocketAddr,
    workspace_used: bool,
    base_workspace_present: bool,
    datagrams_sent: u64,
    wire_bytes_sent: u64,
    max_datagram_bytes: u64,
}

impl ClientSession {
    fn load(cas: &Path) -> Result<Option<Self>, String> {
        let state_path = cas.join(PACKET_STATE_FILE);
        let bytes = match std::fs::read(&state_path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("reading {}: {e}", state_path.display())),
        };
        let v: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("parsing {}: {e}", state_path.display()))?;
        let udp_addr = v["udp_addr"]
            .as_str()
            .ok_or("packet_plane missing udp_addr")?;
        let server_addr: SocketAddr = udp_addr
            .parse()
            .map_err(|e| format!("invalid packet_plane udp_addr {udp_addr:?}: {e}"))?;
        let grant_id = v["grant_id"]
            .as_u64()
            .ok_or("packet_plane missing grant_id")?;
        let lease_epoch16 = v["lease_epoch16"]
            .as_u64()
            .ok_or("packet_plane missing lease_epoch16")? as u16;
        let secret_hex = v["lease_secret_hex"]
            .as_str()
            .ok_or("packet_plane missing lease_secret_hex")?;
        let lease_secret = decode_hex32(secret_hex)?;
        let workspace_id = v["workspace_id"]
            .as_str()
            .ok_or("packet_plane missing workspace_id")?
            .to_string();
        let workspace_used = v["workspace_used"].as_bool().unwrap_or(false);
        let base_workspace_present = v["base_workspace_seeded"].as_bool().unwrap_or(false);

        let window_gen = v["window_gen"].as_u64().unwrap_or(0) as u16;
        let cage_slot = v["cage_slot"].as_u64().unwrap_or(0) as u8;
        let cage_bitmap8 = v["cage_bitmap8"].as_u64().unwrap_or(0) as u8;
        let next_xfer = v["next_xfer"].as_u64().unwrap_or(1) as u16;
        let datagrams_sent = v["datagrams_sent"].as_u64().unwrap_or(0);
        let wire_bytes_sent = v["wire_bytes_sent"].as_u64().unwrap_or(0);
        let max_datagram_bytes = v["max_datagram_bytes"].as_u64().unwrap_or(0);

        let horo = HoroCoordFd00::new(
            [1, 2, 0, 3, 4, 1, 2, 0],
            [2, 0, 1, 2, 0],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            ((grant_id as u32) & 0x0FFF).max(1),
        )
        .map_err(|e| e.to_string())?;
        let mut runner = PacketPlaneRunner::new(
            grant_id,
            lease_epoch16,
            lease_secret,
            workspace_id,
            true,
            horo,
            128,
        );
        runner.set_cursor(window_gen, cage_slot, cage_bitmap8, next_xfer);

        let bind_addr = if server_addr.is_ipv6() {
            "[::1]:0"
        } else {
            "127.0.0.1:0"
        };
        let socket = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("binding Phase 5 UDP client socket {bind_addr}: {e}"))?;
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;

        Ok(Some(Self {
            state_path,
            raw_state: v,
            runner,
            socket,
            server_addr,
            workspace_used,
            base_workspace_present,
            datagrams_sent,
            wire_bytes_sent,
            max_datagram_bytes,
        }))
    }

    fn exchange(&mut self, dgram: &Phase5Datagram) -> Result<(u8, Vec<u8>), String> {
        let raw = dgram.encode().map_err(|e| e.to_string())?;
        if raw.len() > IPV6_MIN_MTU_BYTES || !raw.len().is_multiple_of(64) {
            return Err(format!(
                "Phase 5 datagram len {} violates 64 + 64*K <= 1280 B",
                raw.len()
            ));
        }
        self.socket
            .send_to(&raw, self.server_addr)
            .map_err(|e| format!("Phase 5 UDP send_to {}: {e}", self.server_addr))?;
        self.datagrams_sent += 1;
        self.wire_bytes_sent += raw.len() as u64;
        if (raw.len() as u64) > self.max_datagram_bytes {
            self.max_datagram_bytes = raw.len() as u64;
        }
        let mut reply = [0u8; 2048];
        let (n, _) = self
            .socket
            .recv_from(&mut reply)
            .map_err(|e| format!("Phase 5 UDP recv_from {}: {e}", self.server_addr))?;
        if n == 0 {
            return Err("empty Phase 5 UDP reply".into());
        }
        if reply[0] == 0xFF {
            return Err(format!(
                "caosd Phase 5 packet plane rejected frame: {}",
                String::from_utf8_lossy(&reply[1..n])
            ));
        }
        Ok((reply[0], reply[1..n].to_vec()))
    }

    fn send_batch_expect_oid(&mut self, dgrams: &[Phase5Datagram]) -> Result<Option<String>, String> {
        let mut last_oid = None;
        for d in dgrams {
            let (code, body) = self.exchange(d)?;
            if code == 2 {
                last_oid = Some(String::from_utf8_lossy(&body).trim().to_string());
            }
        }
        Ok(last_oid)
    }

    fn save(&mut self) -> Result<(), String> {
        let (wgen, slot, bmap, nxfer) = self.runner.cursor();
        self.raw_state["workspace_used"] = serde_json::Value::Bool(self.workspace_used);
        self.raw_state["window_gen"] = serde_json::Value::from(wgen);
        self.raw_state["cage_slot"] = serde_json::Value::from(slot);
        self.raw_state["cage_bitmap8"] = serde_json::Value::from(bmap);
        self.raw_state["next_xfer"] = serde_json::Value::from(nxfer);
        self.raw_state["datagrams_sent"] = serde_json::Value::from(self.datagrams_sent);
        self.raw_state["wire_bytes_sent"] = serde_json::Value::from(self.wire_bytes_sent);
        self.raw_state["max_datagram_bytes"] = serde_json::Value::from(self.max_datagram_bytes);
        let text = serde_json::to_vec(&self.raw_state).map_err(|e| e.to_string())?;
        std::fs::write(&self.state_path, text)
            .map_err(|e| format!("saving {}: {e}", self.state_path.display()))
    }
}

fn decode_hex32(s: &str) -> Result<[u8; 32], String> {
    if s.len() != 64 {
        return Err("lease_secret_hex must be 64 hex chars".into());
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&s[2 * i..2 * i + 2], 16)
            .map_err(|e| format!("invalid hex in lease_secret_hex: {e}"))?;
    }
    Ok(out)
}

#[derive(Clone)]
struct LeafInfo {
    mode: &'static str,
    oid: gix::ObjectId,
    bytes: Vec<u8>,
}

/// Collects all non-CAS-symlink leaf files under `root` keyed by relative slash-separated path.
/// Returns `Ok(None)` if any path exceeds 255 bytes or contains an empty directory or CAS symlink
/// that requires direct tree-level `Verb::Mount` assembly.
fn collect_plain_leaves(
    cas_real: &Path,
    root: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, LeafInfo>,
) -> Result<bool, String> {
    let mut saw_any = false;
    for dirent in std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))? {
        saw_any = true;
        let dirent = dirent.map_err(|e| format!("{}: {e}", root.display()))?;
        let name_os = dirent.file_name();
        let Some(name) = name_os.to_str() else {
            return Ok(false);
        };
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if rel.len() > 255 {
            return Ok(false);
        }
        let path = dirent.path();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            if crate::cas_node(&path, cas_real).is_some() {
                return Ok(false);
            }
            let target = std::fs::read_link(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .as_os_str()
                .as_bytes()
                .to_vec();
            let oid = hash_bytes("blob", &target)?;
            out.insert(
                rel,
                LeafInfo {
                    mode: "120000",
                    oid,
                    bytes: target,
                },
            );
        } else if ft.is_dir() {
            if !collect_plain_leaves(cas_real, &path, &rel, out)? {
                return Ok(false);
            }
        } else if ft.is_file() {
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let oid = hash_bytes("blob", &bytes)?;
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            };
            out.insert(rel, LeafInfo { mode, oid, bytes });
        } else {
            return Ok(false);
        }
    }
    // An empty non-root subdirectory cannot be represented by leaf-only LtWorkspace alone.
    if !prefix.is_empty() && !saw_any {
        return Ok(false);
    }
    Ok(true)
}

fn send_raw_object(session: &mut ClientSession, kind: &str, content: &[u8]) -> Result<String, String> {
    let mut raw = format!("{kind} {}\0", content.len()).into_bytes();
    raw.extend_from_slice(content);
    let dgrams = session
        .runner
        .build_curry_chunk_datagrams(2, &raw, &[0; 5])
        .map_err(|e| e.to_string())?;
    session
        .send_batch_expect_oid(&dgrams)?
        .ok_or_else(|| "server returned no OID for raw rotary object".to_string())
}

fn send_hashed_tree_over_rotary(session: &mut ClientSession, node: &Hashed) -> Result<(), String> {
    match &node.body {
        Body::Stored => Ok(()),
        Body::File(path) => {
            let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let _ = send_raw_object(session, "blob", &data)?;
            Ok(())
        }
        Body::Link(target) => {
            let _ = send_raw_object(session, "blob", target)?;
            Ok(())
        }
        Body::Dir(buf, children) => {
            for child in children {
                send_hashed_tree_over_rotary(session, child)?;
            }
            let dgrams = session
                .runner
                .build_mount_tree_datagram(buf)
                .map_err(|e| e.to_string())?;
            let _ = session.send_batch_expect_oid(&dgrams)?;
            Ok(())
        }
        Body::Commit(buf, tree) => {
            send_hashed_tree_over_rotary(session, tree)?;
            let _ = send_raw_object(session, "commit", buf)?;
            Ok(())
        }
    }
}

/// Attempts to execute `caos put <src> <target>` over the Phase 5 `1,280 B` Deictic IPv6 +
/// `Fermat-65537` `Cornet` rotary packet plane when `/cas/.packet_plane.json` is active.
/// Returns `Ok(true)` if handled over Phase 5 UDP, or `Ok(false)` when no packet-plane lease
/// is active (e.g. `CAOS_STORAGE_BACKEND=loose`).
pub(crate) fn try_put_over_packet_plane(
    cas: &Path,
    cas_real: &Path,
    src: &Path,
    target: &Path,
) -> Result<bool, String> {
    let Some(mut session) = ClientSession::load(cas)? else {
        return Ok(false);
    };

    let hashed = hash_path(Some(cas_real), src)?;
    let kind = if hashed.mode.is_tree() {
        "tree"
    } else if hashed.mode.is_commit() {
        "commit"
    } else {
        "blob"
    };

    let is_workspace_upload = !session.workspace_used
        && src.is_dir()
        && target.file_name().and_then(|n| n.to_str()) == Some("newtree");

    if is_workspace_upload {
        let mut new_leaves = BTreeMap::new();
        let plain_ok = collect_plain_leaves(cas_real, src, "", &mut new_leaves)?;
        let mut base_leaves = BTreeMap::new();
        let base_ws_dir = cas.join("args").join("workspace");
        let base_ok = if session.base_workspace_present && base_ws_dir.is_dir() {
            collect_plain_leaves(cas_real, &base_ws_dir, "", &mut base_leaves)?
        } else {
            !session.base_workspace_present
        };

        if plain_ok && base_ok {
            session.workspace_used = true;
            // 1. Deleted leaves (`uvDelete`)
            for old_path in base_leaves.keys() {
                if !new_leaves.contains_key(old_path) {
                    let d = session
                        .runner
                        .build_delete_datagram(old_path, &[0; 5])
                        .map_err(|e| e.to_string())?;
                    let _ = session.exchange(&d)?;
                }
            }
            // 2. Added (`uvPut`) or edited (`uvDeltaPut`) leaves
            for (rel_path, info) in &new_leaves {
                if let Some(old) = base_leaves.get(rel_path) {
                    if old.oid == info.oid && old.mode == info.mode {
                        continue; // Unchanged leaf: 0 packets sent!
                    }
                    let mut b20 = [0u8; 20];
                    b20.copy_from_slice(old.oid.as_bytes());
                    let base_oid = Sha1Oid(b20);
                    let dgrams = session
                        .runner
                        .build_delta_put_or_chunked_sha1_datagrams(
                            rel_path,
                            info.mode,
                            &base_oid,
                            &old.bytes,
                            &info.bytes,
                            &[0; 5],
                        )
                        .map_err(|e| e.to_string())?;
                    let _ = session.send_batch_expect_oid(&dgrams)?;
                } else {
                    let dgrams = session
                        .runner
                        .build_put_or_chunked_datagrams(rel_path, info.mode, &info.bytes, &[0; 5])
                        .map_err(|e| e.to_string())?;
                    let _ = session.send_batch_expect_oid(&dgrams)?;
                }
            }
            // 3. Boundary `uvSeal` -> `rocaos_workspace_checkpoint_tree` (`0` interior trees on wire!)
            let seal = session
                .runner
                .build_seal_checkpoint_datagram()
                .map_err(|e| e.to_string())?;
            let (code, body) = session.exchange(&seal)?;
            let root_hex = if code == 2 {
                String::from_utf8_lossy(&body).trim().to_string()
            } else {
                return Err("caosd returned no root tree OID on Verb::Seal".into());
            };
            if root_hex != hashed.oid.to_string() {
                // Defensive check (e.g. unexpected special mode): ensure exact Git tree match
                send_hashed_tree_over_rotary(&mut session, &hashed)?;
            }
            session.save()?;
            write_placeholder(target, kind, &hashed.oid.to_string())?;
            return Ok(true);
        }
    }

    // Standalone file or result directory (`caos put "$tmp/result" "$cas/out"`):
    // Streams blobs + `Verb::Mount` tree directly over `<= 1,280 B` rotary datagrams.
    send_hashed_tree_over_rotary(&mut session, &hashed)?;
    session.save()?;
    write_placeholder(target, kind, &hashed.oid.to_string())?;
    Ok(true)
}

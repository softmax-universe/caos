# Reliable rotary transport (Selective-ACK over lossy UDP)

`rust/rocaos-packet/src/reliable.rs` delivers packet-plane operations exactly once and in order
over links that drop, reorder, duplicate or corrupt datagrams.

## Use

- `ReliableRunnerTransport::new(grant, epoch, secret)`: `submit()` datagrams from the
  `PacketPlaneRunner` builders, then call `poll(now_ms, link)` until `is_idle()`.
- `ReliableServerEndpoint::new(PacketPlaneServer)`: call `poll(link)` in the server loop.
- `DatagramLink` (non-blocking `send` / `recv`) is implemented for a connected
  `std::net::UdpSocket`, for `UdpReplyLink` (an unconnected server socket) and for both ends of
  the seeded `FaultyLinkSimulator`.
- After a `SYN`, the sender reads the answer from `syn_ack()` and replies with
  `PacketPlaneRunner::build_ack_datagram`.

## Wire format

Every datagram is an ordinary `64 + 64 * K <= 1,280 B` frame: 24 B deictic header, 40 B Cornet
ticket, `K` rotary cells, no padding. Two `PacketKind` values are new: `ReliableData = 6` and
`ReliableSack = 7`. The unsequenced `ingest_wire_datagram` refuses both.

The cells hold one commit with outer verb `Merge`. Its payload is below; integers are big-endian.

Data frame (7 B envelope, then up to 857 B of the original operation):

| Offset | Bytes | Field |
|---|---|---|
| 0 | 1 | version `1` |
| 1 | 4 | sequence number |
| 5 | 1 | original `PacketKind` |
| 6 | 1 | original `Verb` |
| 7 | n | original payload |

SACK frame (19 B, then the reply):

| Offset | Bytes | Field |
|---|---|---|
| 0 | 1 | version `1` |
| 1 | 1 | status: `0` ok, `1` an operation could not be applied |
| 2 | 4 | `ack_seq`: next sequence the server needs; all below it are applied |
| 6 | 8 | `sack_bitmap64`: bit `i` set means `ack_seq + 1 + i` is held |
| 14 | 4 | sequence of the `SYN` that the reply answers |
| 18 | 1 | reply length (`0` or `53`) |
| 19 | n | latest `SYN-ACK` payload, repeated so a lost SACK cannot lose it |

The ticket's `cage_slot` and `window_gen` mirror the low bits of the sequence (data) or of
`ack_seq` (SACK). The 8-packet replay cage is not used here; the sequence window replaces it.
The sequence is inside the cell content sums that the ticket MAC covers, so a relay can call
`rehome_roaming_endpoint` without breaking authentication. The header's overlay coordinate is
not authenticated, and the endpoint never takes a reply address from it: `UdpReplyLink` answers
the socket address that sent the datagram.

## Behaviour

- **Window:** 64 frames. The server rejects anything further ahead and holds at most 63.
- **Retransmission:** timeout `srtt + 4 * rttvar` (8 to 2,000 ticks, 50 before a sample; only
  frames sent once are sampled), doubled per resend up to 16x. A frame is also resent once,
  immediately, when a frame two or more ahead of it is selectively acknowledged. After 40 sends
  the session fails.
- **Duplicates:** a sequence already applied or held changes nothing and is acknowledged again.
- **Corruption:** a damaged frame fails decoding, the ticket MAC (`TicketAuthFailed`) or the
  cell check (`CellCorruption`). It is dropped and recovered by retransmission.
- **Apply failure:** the server stops the session rather than skip an operation, discards held
  frames and partial transfers, and reports status `1`.
- **Preemption:** once the lease moves to a new epoch, older frames fail with
  `StaleEpochFenced`. Held frames and partial `uvCurry` / `RIB1` transfers of the old epoch are
  discarded. Operations already applied before the new lease stay applied. The old sender gets
  no SACK and eventually fails.
- **Session lifetime:** one transport per lease epoch, starting at sequence 0. A restarted
  sender needs a new lease. Session state is in memory, like the lease ledger.
- **Not supported:** `CinvVaultOp`, whose unboxed reply does not fit this SACK format. There is
  no congestion control beyond the fixed window and timeout backoff.

## Measured retransmission overhead

`cargo test --test reliable_lossy_link lossy_reordering -- --nocapture`. Each row sums seeds
1, 2 and 3 of the 32-step session (1,449 data frames, 1,740,096 B first sends). The loss rate
applies in both directions, with 15% reordering (up to 12 extra ticks on a 3-tick delay), 10%
duplication, 1% single-bit corruption and mid-session roaming.

| Loss | Fast resends | Timeout resends | Resent bytes / first-send bytes | SACK bytes / first-send bytes |
|---|---|---|---|---|
| 1% | 196 | 17 | 14.9% | 23.5% |
| 5% | 261 | 26 | 20.2% | 23.0% |
| 10% | 316 | 30 | 24.1% | 22.8% |

The overhead at 1% loss is far above the loss rate. The likely cause is the two-frame fast
resend threshold: with this much reordering, many frames that are only late are resent. A higher
threshold would save bytes and recover real losses later. SACKs are sent once per accepted
frame and are not batched.

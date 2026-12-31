//! Seeded, tick-driven, two-direction lossy datagram link for deterministic transport tests.

use std::io;

use crate::{DatagramLink, HoroCoordFd00, Phase5Datagram};

/// Per-mille fault probabilities, applied independently in both directions.
#[derive(Clone, Copy, Debug)]
pub struct FaultConfig {
    pub drop_per_mille: u32,
    /// Chance that a datagram is held back behind later ones.
    pub reorder_per_mille: u32,
    /// Extra ticks a reordered datagram is held back (`1..=reorder_window`).
    pub reorder_window: u64,
    pub duplicate_per_mille: u32,
    /// Chance that one bit of the datagram is flipped.
    pub bitflip_per_mille: u32,
    /// One-way delay in ticks.
    pub delay: u64,
}

impl Default for FaultConfig {
    fn default() -> Self {
        Self {
            drop_per_mille: 0,
            reorder_per_mille: 0,
            reorder_window: 8,
            duplicate_per_mille: 0,
            bitflip_per_mille: 0,
            delay: 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FaultStats {
    pub sent: u64,
    pub dropped: u64,
    pub reordered: u64,
    pub duplicated: u64,
    pub bitflipped: u64,
    pub relayed_rehomed: u64,
    pub max_datagram_len: usize,
    pub bad_length: u64,
}

pub struct FaultyLinkSimulator {
    pub config: FaultConfig,
    pub stats: FaultStats,
    rng: u64,
    now: u64,
    order: u64,
    /// `(due tick, send order, towards the server, bytes)`.
    queue: Vec<(u64, u64, bool, Vec<u8>)>,
    relay_horo: Option<HoroCoordFd00>,
}

impl FaultyLinkSimulator {
    pub fn new(seed: u64, config: FaultConfig) -> Self {
        Self {
            config,
            stats: FaultStats::default(),
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            now: 0,
            order: 0,
            queue: Vec::new(),
            relay_horo: None,
        }
    }

    fn random(&mut self) -> u64 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn chance(&mut self, per_mille: u32) -> bool {
        (self.random() >> 32) % 1000 < u64::from(per_mille)
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn advance(&mut self, ticks: u64) {
        self.now += ticks;
    }

    /// From now on a relay counter-rotates every datagram it forwards to `horo`, as a roaming
    /// laptop's confocal relay does.
    pub fn relay_rehome(&mut self, horo: HoroCoordFd00) {
        self.relay_horo = Some(horo);
    }

    /// The runner's side of the link.
    pub fn client(&mut self) -> FaultyEnd<'_> {
        FaultyEnd {
            sim: self,
            is_client: true,
        }
    }

    /// The server's side of the link.
    pub fn server(&mut self) -> FaultyEnd<'_> {
        FaultyEnd {
            sim: self,
            is_client: false,
        }
    }

    fn push(&mut self, to_server: bool, datagram: &[u8]) {
        self.stats.sent += 1;
        self.stats.max_datagram_len = self.stats.max_datagram_len.max(datagram.len());
        if datagram.len() < 128 || datagram.len() > 1280 || !datagram.len().is_multiple_of(64) {
            self.stats.bad_length += 1;
        }
        let mut bytes = datagram.to_vec();
        if let Some(horo) = self.relay_horo {
            if let Ok(mut d) = Phase5Datagram::decode(&bytes) {
                if d.rehome_roaming_endpoint(horo).is_ok() {
                    if let Ok(moved) = d.encode() {
                        bytes = moved;
                        self.stats.relayed_rehomed += 1;
                    }
                }
            }
        }
        if self.chance(self.config.drop_per_mille) {
            self.stats.dropped += 1;
            return;
        }
        let copies = if self.chance(self.config.duplicate_per_mille) {
            self.stats.duplicated += 1;
            2
        } else {
            1
        };
        for _ in 0..copies {
            let mut copy = bytes.clone();
            if !copy.is_empty() && self.chance(self.config.bitflip_per_mille) {
                let bit = self.random() as usize % (copy.len() * 8);
                copy[bit / 8] ^= 1 << (bit % 8);
                self.stats.bitflipped += 1;
            }
            let mut due = self.now + self.config.delay;
            if self.chance(self.config.reorder_per_mille) {
                due += 1 + self.random() % self.config.reorder_window.max(1);
                self.stats.reordered += 1;
            }
            self.order += 1;
            self.queue.push((due, self.order, to_server, copy));
        }
    }

    fn pop(&mut self, to_server: bool) -> Option<Vec<u8>> {
        let now = self.now;
        let index = self
            .queue
            .iter()
            .enumerate()
            .filter(|(_, p)| p.2 == to_server && p.0 <= now)
            .min_by_key(|(_, p)| (p.0, p.1))?
            .0;
        Some(self.queue.swap_remove(index).3)
    }
}

/// One end of a [`FaultyLinkSimulator`].
pub struct FaultyEnd<'a> {
    sim: &'a mut FaultyLinkSimulator,
    is_client: bool,
}

impl DatagramLink for FaultyEnd<'_> {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()> {
        self.sim.push(self.is_client, datagram);
        Ok(())
    }

    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.sim.pop(!self.is_client))
    }
}

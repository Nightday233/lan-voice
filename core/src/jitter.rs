//! Adaptive-enough jitter buffer with packet-loss concealment signalling.
//!
//! Packets are buffered by RTP-style sequence number. Playout starts once either
//! `target_packets` frames are queued or the oldest packet has waited `target * 20 ms`.
//! A missing frame in the middle of a stream produces `Conceal` (the caller feeds Opus
//! PLC); after `MAX_CONSECUTIVE_PLC` empty polls the buffer declares starvation and
//! fast-resumes on the next arriving packet.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const FRAME_MS: u64 = 20;
pub const TARGET_DELAY_PACKETS: usize = 3;
pub const MAX_CONSECUTIVE_PLC: u32 = 5;
/// A jump bigger than this is treated as a stream restart rather than loss.
pub const MAX_GAP: u32 = 50;
const MAX_BUFFERED: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitterOutput {
    /// A real packet payload in sequence order.
    Frame(Vec<u8>),
    /// The expected packet is missing: decode with packet-loss concealment.
    Conceal,
    /// Nothing to play: output silence.
    Silence,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JitterStats {
    pub received: u64,
    pub duplicates: u64,
    pub late: u64,
    pub reordered: u64,
    pub lost: u64,
    pub buffered: usize,
}

pub struct JitterBuffer {
    frames: BTreeMap<u32, Vec<u8>>,
    next_seq: Option<u32>,
    started: bool,
    fast_resume: bool,
    first_arrival: Option<Instant>,
    target_packets: usize,
    conceal_run: u32,
    highest_seq: Option<u32>,
    received: u64,
    duplicates: u64,
    late: u64,
    reordered: u64,
    lost: u64,
}

impl JitterBuffer {
    pub fn new(target_packets: usize) -> Self {
        Self {
            frames: BTreeMap::new(),
            next_seq: None,
            started: false,
            fast_resume: false,
            first_arrival: None,
            target_packets: target_packets.max(1),
            conceal_run: 0,
            highest_seq: None,
            received: 0,
            duplicates: 0,
            late: 0,
            reordered: 0,
            lost: 0,
        }
    }

    pub fn push(&mut self, seq: u32, payload: Vec<u8>, now: Instant) {
        if self.started {
            if let Some(n) = self.next_seq {
                if seq < n {
                    self.late += 1;
                    return;
                }
            }
        }
        if self.frames.contains_key(&seq) {
            self.duplicates += 1;
            return;
        }
        if let Some(h) = self.highest_seq {
            if seq < h {
                self.reordered += 1;
            } else {
                self.highest_seq = Some(seq);
            }
        } else {
            self.highest_seq = Some(seq);
        }
        if self.frames.len() >= MAX_BUFFERED {
            // Extremely out-of-order backlog: drop the oldest queued frame.
            if let Some((&oldest, _)) = self.frames.iter().next() {
                self.frames.remove(&oldest);
                self.lost += 1;
            }
        }
        self.frames.insert(seq, payload);
        self.received += 1;
        if self.first_arrival.is_none() {
            self.first_arrival = Some(now);
        }
    }

    pub fn poll(&mut self, now: Instant) -> JitterOutput {
        loop {
            if !self.started {
                if self.frames.is_empty() {
                    return JitterOutput::Silence;
                }
                let waited_enough = self
                    .first_arrival
                    .map(|t| now.saturating_duration_since(t) >= self.target_wait())
                    .unwrap_or(false);
                let enough = self.frames.len() >= self.effective_target() || waited_enough;
                if !enough {
                    return JitterOutput::Silence;
                }
                self.started = true;
                self.fast_resume = false;
                self.conceal_run = 0;
                self.next_seq = self.frames.keys().next().copied();
            }

            let n = match self.next_seq {
                Some(n) => n,
                None => return JitterOutput::Silence,
            };

            if let Some(frame) = self.frames.remove(&n) {
                self.next_seq = Some(n.wrapping_add(1));
                self.conceal_run = 0;
                return JitterOutput::Frame(frame);
            }

            match self.frames.keys().next().copied() {
                Some(first) => {
                    let gap = first.wrapping_sub(n);
                    if gap > MAX_GAP {
                        // Stream restarted (peer stopped then resumed after a long gap).
                        self.next_seq = Some(first);
                        self.conceal_run = 0;
                        continue;
                    }
                    self.next_seq = Some(n.wrapping_add(1));
                    self.conceal_run += 1;
                    self.lost += 1;
                    return JitterOutput::Conceal;
                }
                None => {
                    if self.conceal_run < MAX_CONSECUTIVE_PLC {
                        self.conceal_run += 1;
                        self.next_seq = Some(n.wrapping_add(1));
                        self.lost += 1;
                        return JitterOutput::Conceal;
                    }
                    // Starved: wait for fresh packets and fast-resume when one arrives.
                    self.started = false;
                    self.fast_resume = true;
                    self.next_seq = None;
                    self.first_arrival = None;
                    self.conceal_run = 0;
                    return JitterOutput::Silence;
                }
            }
        }
    }

    fn effective_target(&self) -> usize {
        // After starvation, resume with the first packet instead of re-buffering 60 ms.
        if self.fast_resume {
            1
        } else {
            self.target_packets
        }
    }

    fn target_wait(&self) -> Duration {
        Duration::from_millis(FRAME_MS * self.target_packets as u64)
    }

    pub fn stats(&self) -> JitterStats {
        JitterStats {
            received: self.received,
            duplicates: self.duplicates,
            late: self.late,
            reordered: self.reordered,
            lost: self.lost,
            buffered: self.frames.len(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.target_packets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(n: u8) -> Vec<u8> {
        vec![n; 4]
    }

    #[test]
    fn prebuffers_then_plays_in_order() {
        let mut jb = JitterBuffer::new(3);
        let t0 = Instant::now();
        jb.push(10, frame(1), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Silence);
        jb.push(11, frame(2), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Silence);
        jb.push(12, frame(3), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(1)));
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(2)));
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(3)));
    }

    #[test]
    fn starts_after_target_wait_even_with_few_packets() {
        let mut jb = JitterBuffer::new(3);
        let t0 = Instant::now();
        jb.push(5, frame(1), t0);
        assert_eq!(jb.poll(t0 + Duration::from_millis(30)), JitterOutput::Silence);
        assert_eq!(
            jb.poll(t0 + Duration::from_millis(60)),
            JitterOutput::Frame(frame(1))
        );
    }

    #[test]
    fn reordered_packets_come_out_in_sequence() {
        let mut jb = JitterBuffer::new(2);
        let t0 = Instant::now();
        jb.push(1, frame(1), t0);
        jb.push(3, frame(3), t0);
        jb.push(2, frame(2), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(1)));
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(2)));
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(3)));
        assert_eq!(jb.stats().reordered, 1);
    }

    #[test]
    fn missing_packet_signals_conceal_then_continues() {
        let mut jb = JitterBuffer::new(2);
        let t0 = Instant::now();
        jb.push(0, frame(0), t0);
        jb.push(2, frame(2), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(0)));
        assert_eq!(jb.poll(t0), JitterOutput::Conceal);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(2)));
        assert_eq!(jb.stats().lost, 1);
    }

    #[test]
    fn duplicates_and_late_packets_are_dropped() {
        let mut jb = JitterBuffer::new(2);
        let t0 = Instant::now();
        jb.push(4, frame(4), t0);
        jb.push(4, frame(4), t0);
        jb.push(5, frame(5), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(4)));
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(5)));
        jb.push(5, frame(5), t0); // late: already played
        let s = jb.stats();
        assert_eq!(s.duplicates, 1);
        assert_eq!(s.late, 1);
    }

    #[test]
    fn starves_after_five_conceals_and_fast_resumes() {
        let mut jb = JitterBuffer::new(3);
        let t0 = Instant::now();
        jb.push(0, frame(0), t0);
        jb.push(1, frame(1), t0);
        jb.push(2, frame(2), t0);
        assert!(matches!(jb.poll(t0), JitterOutput::Frame(_)));
        // Drain remaining real frames
        assert!(matches!(jb.poll(t0), JitterOutput::Frame(_)));
        assert!(matches!(jb.poll(t0), JitterOutput::Frame(_)));
        for _ in 0..MAX_CONSECUTIVE_PLC {
            assert_eq!(jb.poll(t0), JitterOutput::Conceal);
        }
        assert_eq!(jb.poll(t0), JitterOutput::Silence);
        // Fresh packet resumes immediately with no 60 ms prebuffer
        jb.push(40, frame(40), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(40)));
    }

    #[test]
    fn huge_gap_resyncs_to_new_stream() {
        let mut jb = JitterBuffer::new(1);
        let t0 = Instant::now();
        jb.push(1, frame(1), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(1)));
        jb.push(500, frame(50), t0);
        assert_eq!(jb.poll(t0), JitterOutput::Frame(frame(50)));
    }
}

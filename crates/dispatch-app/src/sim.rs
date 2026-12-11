// SPDX-License-Identifier: GPL-3.0-or-later
//! Several stations sharing one simulated channel in virtual time, each on its own thread.
//!
//! A station that asks for audio up to time t1 waits until every other station has committed
//! to not transmitting anything that starts before t1 (it is itself waiting for audio past t1,
//! idling past t1, or has finished). So the simulation runs as fast as the receivers decode and
//! is deterministic for a given seed. Every ordered pair of stations has its own fading link
//! (`dispatch_core::channel`) for the whole run, and each receiver has its own noise.

use crate::air::Air;
use dispatch_core::channel::{noise_sigma, normal_at, Link, Rng};
use dispatch_core::FS;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

struct Txn {
    from: usize,
    t0: f64,
    x: Arc<Vec<f64>>,
    seen: HashMap<usize, Arc<Vec<f64>>>, // as received by each station, through its link
}

struct State {
    txns: Vec<Txn>,
    committed: Vec<f64>,
    done: Vec<bool>,
}

pub struct Ether {
    state: Mutex<State>,
    cv: Condvar,
    links: HashMap<(usize, usize), Link>,
    snr_db: f64,
    seed: u64,
}

impl Ether {
    /// `n` stations, channel `paths` (`channel::preset`) for a run of up to `duration_s` seconds.
    /// Each direction has its own fading and a frequency offset of up to +-2 Hz.
    pub fn new(
        n: usize,
        paths: &[(f64, f64)],
        snr_db: f64,
        duration_s: f64,
        seed: u64,
    ) -> Arc<Ether> {
        let mut rng = Rng::new(seed);
        let mut links = HashMap::new();
        for a in 0..n {
            for b in 0..n {
                if a != b {
                    let df = 4.0 * rng.uniform() - 2.0;
                    links.insert((a, b), Link::new(paths, duration_s, df, &mut rng));
                }
            }
        }
        Arc::new(Ether {
            state: Mutex::new(State {
                txns: Vec::new(),
                committed: vec![0.0; n],
                done: vec![false; n],
            }),
            cv: Condvar::new(),
            links,
            snr_db,
            seed,
        })
    }

    /// The radio of station `id`.
    pub fn air(self: &Arc<Self>, id: usize) -> SimAir {
        SimAir {
            ether: self.clone(),
            id,
            now: 0.0,
        }
    }
}

pub struct SimAir {
    ether: Arc<Ether>,
    id: usize,
    now: f64,
}

impl SimAir {
    fn commit(&self, t: f64) {
        let mut st = self.ether.state.lock().unwrap();
        if t > st.committed[self.id] {
            st.committed[self.id] = t;
        }
        self.ether.cv.notify_all();
    }
}

impl Drop for SimAir {
    fn drop(&mut self) {
        let mut st = self.ether.state.lock().unwrap();
        st.done[self.id] = true;
        self.ether.cv.notify_all();
    }
}

fn idx(t: f64) -> i64 {
    (t * FS as f64).round() as i64
}

impl Air for SimAir {
    fn now(&self) -> f64 {
        self.now
    }

    fn capture(&mut self, t0: f64, t1: f64) -> Vec<f64> {
        let e = &self.ether;
        let mut st = e.state.lock().unwrap();
        if t1 > st.committed[self.id] {
            st.committed[self.id] = t1;
        }
        e.cv.notify_all();
        let me = self.id;
        st =
            e.cv.wait_while(st, |s| {
                (0..s.committed.len()).any(|j| j != me && !s.done[j] && s.committed[j] < t1)
            })
            .unwrap();
        let (i0, i1) = (idx(t0), idx(t1));
        let n = (i1 - i0).max(0) as usize;
        let mut y = vec![0.0; n];
        for tx in st.txns.iter_mut().filter(|t| t.from != me) {
            let (s0, s1) = (idx(tx.t0), idx(tx.t0) + tx.x.len() as i64);
            if s1 <= i0 || s0 >= i1 {
                continue;
            }
            let link = &e.links[&(tx.from, me)];
            let (x, t) = (tx.x.clone(), tx.t0);
            let r = tx
                .seen
                .entry(me)
                .or_insert_with(|| Arc::new(link.apply(&x, t)))
                .clone();
            for k in s0.max(i0)..s1.min(i1) {
                y[(k - i0) as usize] += r[(k - s0) as usize];
            }
        }
        drop(st);
        let s = noise_sigma(e.snr_db);
        let seed = e.seed ^ (0x5EED_0000 + me as u64);
        for (k, v) in y.iter_mut().enumerate() {
            *v += s * normal_at(seed, (i0 + k as i64) as u64);
        }
        self.now = self.now.max(t1);
        y
    }

    fn transmit(&mut self, t0: f64, x: &[f64]) {
        let t0 = t0.max(self.now);
        let mut st = self.ether.state.lock().unwrap();
        st.txns.push(Txn {
            from: self.id,
            t0,
            x: Arc::new(x.to_vec()),
            seen: HashMap::new(),
        });
        drop(st);
        self.now = t0 + x.len() as f64 / FS as f64;
        self.commit(self.now);
    }

    fn idle_until(&mut self, t: f64) {
        self.now = self.now.max(t);
        self.commit(self.now);
    }
}

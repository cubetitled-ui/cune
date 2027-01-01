use std::cell::RefCell;
use std::env;
use std::rc::Rc;

const MOD: i64 = 1_000_000_007;

#[inline]
fn next_lcg(seed: &mut i64) -> i64 {
    *seed = (*seed * 48271) % 2147483647;
    *seed
}

struct Node {
    _id: i64,
    weight: i64,
    next: Option<Rc<RefCell<Node>>>,
    peer: Option<Rc<RefCell<Node>>>,
    extra: Vec<Rc<RefCell<Node>>>,
}

fn build_walk_and_drop(round: i64, ring_size: i64, seed: &mut i64) -> i64 {
    let rs = ring_size as usize;
    let mut nodes: Vec<Rc<RefCell<Node>>> = Vec::with_capacity(rs);
    for i in 0..ring_size {
        let w = next_lcg(seed) % 10_000;
        nodes.push(Rc::new(RefCell::new(Node {
            _id: round * ring_size + i,
            weight: w,
            next: None,
            peer: None,
            extra: Vec::new(),
        })));
    }

    for i in 0..ring_size {
        let idx = i as usize;
        let next = Rc::clone(&nodes[((i + 1) % ring_size) as usize]);
        let stride = 1 + (next_lcg(seed) % (ring_size - 1));
        let peer = Rc::clone(&nodes[((i + stride) % ring_size) as usize]);
        let mut cur = nodes[idx].borrow_mut();
        cur.next = Some(next);
        cur.peer = Some(peer);
        if i % 4 == 0 {
            cur.extra
                .push(Rc::clone(&nodes[((i + 17) % ring_size) as usize]));
            cur.extra
                .push(Rc::clone(&nodes[((i + 73) % ring_size) as usize]));
        }
    }

    let mut acc: i64 = 0;
    let mut cur = Rc::clone(&nodes[0]);
    let steps = ring_size * 2;
    for s in 0..steps {
        let (w, pw, ew, step_next) = {
            let b = cur.borrow();
            let pw = b.peer.as_ref().map(|p| p.borrow().weight % 97).unwrap_or(0);
            let ew = if !b.extra.is_empty() {
                b.extra[0].borrow().weight % 31
            } else {
                0
            };
            let nxt = if s % 3 == 0 {
                Rc::clone(b.peer.as_ref().unwrap())
            } else {
                Rc::clone(b.next.as_ref().unwrap())
            };
            (b.weight, pw, ew, nxt)
        };
        acc = (acc + w + pw + ew) % MOD;
        cur = step_next;
    }

    // Rc<RefCell<Node>> has no cycle collector; break strong cycles explicitly.
    for n in &nodes {
        let mut b = n.borrow_mut();
        b.next = None;
        b.peer = None;
        b.extra.clear();
    }
    acc
}

fn main() {
    let rounds: i64 = env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let ring_size: i64 = 500;
    let mut seed: i64 = 31_415_926;
    let mut checksum: i64 = 0;

    for r in 0..rounds {
        checksum = (checksum + build_walk_and_drop(r, ring_size, &mut seed)) % MOD;
    }

    println!(
        "rounds={} nodes={} checksum={}",
        rounds,
        rounds * ring_size,
        checksum
    );
}

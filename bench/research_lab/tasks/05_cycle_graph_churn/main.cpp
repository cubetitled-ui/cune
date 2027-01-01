#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <memory>
#include <vector>

static constexpr int64_t MOD = 1000000007;

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

struct Node {
    int64_t id;
    int64_t weight;
    std::shared_ptr<Node> next;
    std::shared_ptr<Node> peer;
    std::vector<std::shared_ptr<Node>> extra;

    Node(int64_t id_, int64_t weight_) : id(id_), weight(weight_) {}
};

static int64_t build_walk_and_drop(int64_t round, int64_t ring_size, int64_t& seed) {
    std::vector<std::shared_ptr<Node>> nodes;
    nodes.reserve(static_cast<size_t>(ring_size));
    for (int64_t i = 0; i < ring_size; ++i) {
        int64_t w = next_lcg(seed) % 10000;
        nodes.push_back(std::make_shared<Node>(round * ring_size + i, w));
    }

    for (int64_t i = 0; i < ring_size; ++i) {
        size_t idx = static_cast<size_t>(i);
        nodes[idx]->next = nodes[static_cast<size_t>((i + 1) % ring_size)];
        int64_t stride = 1 + (next_lcg(seed) % (ring_size - 1));
        nodes[idx]->peer = nodes[static_cast<size_t>((i + stride) % ring_size)];
        if (i % 4 == 0) {
            nodes[idx]->extra.push_back(nodes[static_cast<size_t>((i + 17) % ring_size)]);
            nodes[idx]->extra.push_back(nodes[static_cast<size_t>((i + 73) % ring_size)]);
        }
    }

    int64_t acc = 0;
    std::shared_ptr<Node> cur = nodes[0];
    int64_t steps = ring_size * 2;
    for (int64_t s = 0; s < steps; ++s) {
        int64_t pw = cur->peer ? (cur->peer->weight % 97) : 0;
        int64_t ew = 0;
        if (!cur->extra.empty()) {
            ew = cur->extra[0]->weight % 31;
        }
        acc = (acc + cur->weight + pw + ew) % MOD;
        if (s % 3 == 0) {
            cur = cur->peer;
        } else {
            cur = cur->next;
        }
    }

    // std::shared_ptr has no cycle collector; break strong cycles explicitly.
    for (auto& n : nodes) {
        n->next.reset();
        n->peer.reset();
        n->extra.clear();
    }
    return acc;
}

int main(int argc, char** argv) {
    int64_t rounds = (argc > 1) ? std::atoll(argv[1]) : 400;
    const int64_t ring_size = 500;
    int64_t seed = 31415926;
    int64_t checksum = 0;

    for (int64_t r = 0; r < rounds; ++r) {
        checksum = (checksum + build_walk_and_drop(r, ring_size, seed)) % MOD;
    }

    std::cout << "rounds=" << rounds << " nodes=" << (rounds * ring_size)
              << " checksum=" << checksum << "\n";
    return 0;
}

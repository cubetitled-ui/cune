#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <vector>

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 200000;
    if (n < 4) {
        n = 4;
    }
    const int64_t MOD = 1000000007;

    int64_t seed = 1234567;
    std::vector<int64_t> offsets;
    std::vector<int64_t> edges;
    offsets.reserve(static_cast<size_t>(n + 1));

    for (int64_t u = 0; u < n; ++u) {
        offsets.push_back(static_cast<int64_t>(edges.size()));
        int64_t deg = 4 + (next_lcg(seed) % 5);
        for (int64_t k = 0; k < deg; ++k) {
            int64_t v = next_lcg(seed) % n;
            edges.push_back(v);
        }
    }
    offsets.push_back(static_cast<int64_t>(edges.size()));

    std::vector<int64_t> dist(static_cast<size_t>(n), -1);
    std::vector<int64_t> queue;
    int64_t sources[4] = {0, n / 4, n / 2, (3 * n) / 4};

    int64_t total_reached = 0;
    int64_t total_dist = 0;
    int64_t max_dist_all = 0;
    int64_t weighted = 0;

    for (int s_idx = 0; s_idx < 4; ++s_idx) {
        for (int64_t i = 0; i < n; ++i) {
            dist[static_cast<size_t>(i)] = -1;
        }
        queue.clear();
        int64_t src = sources[s_idx];
        dist[static_cast<size_t>(src)] = 0;
        queue.push_back(src);

        size_t head = 0;
        while (head < queue.size()) {
            int64_t u = queue[head++];
            int64_t du = dist[static_cast<size_t>(u)];
            int64_t start = offsets[static_cast<size_t>(u)];
            int64_t end = offsets[static_cast<size_t>(u + 1)];
            for (int64_t e = start; e < end; ++e) {
                int64_t v = edges[static_cast<size_t>(e)];
                if (dist[static_cast<size_t>(v)] == -1) {
                    dist[static_cast<size_t>(v)] = du + 1;
                    queue.push_back(v);
                }
            }
        }

        int64_t reached = static_cast<int64_t>(queue.size());
        int64_t max_d = 0;
        int64_t sum_d = 0;
        for (int64_t i = 0; i < n; ++i) {
            int64_t d = dist[static_cast<size_t>(i)];
            if (d >= 0) {
                sum_d += d;
                if (d > max_d) {
                    max_d = d;
                }
                weighted = (weighted + (i % 997) * d) % MOD;
            }
        }
        total_reached += reached;
        total_dist += sum_d;
        if (max_d > max_dist_all) {
            max_dist_all = max_d;
        }
    }

    std::cout << "nodes=" << n << " edges=" << edges.size()
              << " reached=" << total_reached << " max_dist=" << max_dist_all
              << " dist_sum=" << total_dist << " weighted=" << weighted << "\n";
    return 0;
}

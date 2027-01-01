#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <vector>

static constexpr int64_t MOD = 1000000007LL;

static inline int64_t next_lcg(int64_t seed) {
    return (seed * 48271LL) % 2147483647LL;
}

static inline int64_t norm(int64_t x) {
    int64_t r = x % MOD;
    return (r < 0) ? (r + MOD) : r;
}

static void sift_down(std::vector<int64_t>& a, int64_t start, int64_t end) {
    int64_t root = start;
    while (true) {
        int64_t child = 2 * root + 1;
        if (child >= end) {
            break;
        }
        int64_t swap_idx = root;
        if (a[static_cast<size_t>(swap_idx)] < a[static_cast<size_t>(child)]) {
            swap_idx = child;
        }
        int64_t right = child + 1;
        if (right < end && a[static_cast<size_t>(swap_idx)] < a[static_cast<size_t>(right)]) {
            swap_idx = right;
        }
        if (swap_idx == root) {
            break;
        }
        int64_t tmp = a[static_cast<size_t>(root)];
        a[static_cast<size_t>(root)] = a[static_cast<size_t>(swap_idx)];
        a[static_cast<size_t>(swap_idx)] = tmp;
        root = swap_idx;
    }
}

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 200000;
    if (n < 1) {
        n = 1;
    }
    int64_t seed = 112233445LL;

    std::vector<int64_t> a;
    a.reserve(static_cast<size_t>(n));
    for (int64_t i = 0; i < n; ++i) {
        seed = next_lcg(seed);
        int64_t val = ((seed * 1000003LL) % MOD) - 500000003LL;
        a.push_back(val);
    }

    for (int64_t start = n / 2 - 1; start >= 0; --start) {
        sift_down(a, start, n);
    }
    for (int64_t end = n - 1; end > 0; --end) {
        int64_t tmp = a[0];
        a[0] = a[static_cast<size_t>(end)];
        a[static_cast<size_t>(end)] = tmp;
        sift_down(a, 0, end);
    }

    int64_t violations = 0;
    int64_t hash = 0;
    for (int64_t i = 0; i < n; ++i) {
        if (i > 0 && a[static_cast<size_t>(i - 1)] > a[static_cast<size_t>(i)]) {
            violations += 1;
        }
        hash = norm(hash + norm(a[static_cast<size_t>(i)]) * ((i % 97) + 1));
    }

    std::cout << "n=" << n << " violations=" << violations << " hash=" << hash
              << " first=" << a[0] << " mid=" << a[static_cast<size_t>(n / 2)]
              << " last=" << a[static_cast<size_t>(n - 1)] << "\n";
    return 0;
}

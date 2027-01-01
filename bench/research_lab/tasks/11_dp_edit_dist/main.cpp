#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <string>
#include <vector>

static constexpr int64_t MOD = 1000000007LL;

static inline int64_t next_lcg(int64_t seed) {
    return (seed * 48271LL) % 2147483647LL;
}

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 1200;
    if (n < 1) {
        n = 1;
    }
    const char* alpha = "abcdefgh";
    int64_t seed = 314159265LL;

    std::string a;
    std::string b;
    a.reserve(static_cast<size_t>(n));
    b.reserve(static_cast<size_t>(n));
    for (int64_t i = 0; i < n; ++i) {
        seed = next_lcg(seed);
        a.push_back(alpha[seed % 8]);
    }
    for (int64_t i = 0; i < n; ++i) {
        seed = next_lcg(seed);
        b.push_back(alpha[seed % 8]);
    }

    std::vector<int64_t> prev(static_cast<size_t>(n + 1));
    std::vector<int64_t> cur(static_cast<size_t>(n + 1));
    for (int64_t j = 0; j <= n; ++j) {
        prev[static_cast<size_t>(j)] = j;
    }

    for (int64_t i = 1; i <= n; ++i) {
        cur[0] = i;
        unsigned char ca = static_cast<unsigned char>(a[static_cast<size_t>(i - 1)]);
        for (int64_t j = 1; j <= n; ++j) {
            unsigned char cb = static_cast<unsigned char>(b[static_cast<size_t>(j - 1)]);
            int64_t cost = (ca == cb) ? 0 : 1;
            int64_t del = prev[static_cast<size_t>(j)] + 1;
            int64_t ins = cur[static_cast<size_t>(j - 1)] + 1;
            int64_t sub = prev[static_cast<size_t>(j - 1)] + cost;
            int64_t best = std::min(del, ins);
            if (sub < best) {
                best = sub;
            }
            cur[static_cast<size_t>(j)] = best;
        }
        std::swap(prev, cur);
    }

    int64_t checksum = 0;
    for (int64_t j = 0; j <= n; ++j) {
        checksum = (checksum + prev[static_cast<size_t>(j)] * ((j % 97) + 1)) % MOD;
    }
    std::cout << "n=" << n << " dist=" << prev[static_cast<size_t>(n)] << " checksum=" << checksum << "\n";
    return 0;
}

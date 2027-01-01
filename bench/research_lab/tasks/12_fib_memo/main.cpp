#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <unordered_map>

static constexpr int64_t MOD = 1000000007LL;

static inline int64_t next_lcg(int64_t seed) {
    return (seed * 48271LL) % 2147483647LL;
}

static int64_t rec(int64_t k, std::unordered_map<int64_t, int64_t>& memo) {
    if (k <= 2) {
        return k;
    }
    auto it = memo.find(k);
    if (it != memo.end()) {
        return it->second;
    }
    int64_t a = rec(k / 2, memo);
    int64_t b = rec(k / 3, memo);
    int64_t c = rec((k * 2) / 3, memo);
    int64_t val = (a + b + c + (k % 97)) % MOD;
    memo.emplace(k, val);
    return val;
}

int main(int argc, char** argv) {
    int64_t queries = (argc > 1) ? std::atoll(argv[1]) : 20000;
    if (queries < 1) {
        queries = 1;
    }
    int64_t seed = 246813579LL;
    std::unordered_map<int64_t, int64_t> memo;
    int64_t total = 0;

    for (int64_t i = 0; i < queries; ++i) {
        seed = next_lcg(seed);
        int64_t k = 1 + (seed % 10000000LL);
        total = (total + rec(k, memo)) % MOD;
    }

    std::cout << "queries=" << queries << " unique=" << memo.size() << " sum=" << total << "\n";
    return 0;
}

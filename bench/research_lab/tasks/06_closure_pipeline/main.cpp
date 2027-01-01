#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <ranges>
#include <vector>

static constexpr int64_t MOD = 1000000007;

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

int main(int argc, char** argv) {
    int64_t rounds = (argc > 1) ? std::atoll(argv[1]) : 30;
    const int64_t n = 100000;
    int64_t seed = 20261229;

    std::vector<int64_t> xs;
    xs.reserve(static_cast<size_t>(n));
    for (int64_t i = 0; i < n; ++i) {
        xs.push_back((next_lcg(seed) % 100000) + 1);
    }

    int64_t total = 0;
    for (int64_t r = 0; r < rounds; ++r) {
        int64_t scale = 3 + (r % 7);
        int64_t offset = 11 + ((r * 13) % 97);
        int64_t modulus = 10007 + (r % 5) * 100;
        int64_t thresh = 2500 + ((r * 211) % 5000);
        int64_t bias = 5 + (r % 19);
        int64_t factor = 2 + (r % 5);

        auto f1 = [scale, offset, modulus, bias](int64_t x) {
            return ((x * scale + offset) % modulus) + bias;
        };
        auto pred = [thresh](int64_t x) {
            return (x % 2 == 0) || (x > thresh);
        };
        auto f2 = [scale, bias](int64_t x) {
            return (x * (scale + 1) + bias) % 100003;
        };
        auto red = [factor](int64_t acc, int64_t x) {
            return (acc + x * factor) % MOD;
        };

        int64_t acc = 0;
        auto pipe = xs | std::views::transform(f1) | std::views::filter(pred) |
                    std::views::transform(f2);
        for (int64_t v : pipe) {
            acc = red(acc, v);
        }
        total = (total + acc) % MOD;
    }

    std::cout << "n=" << n << " rounds=" << rounds << " total=" << total << "\n";
    return 0;
}

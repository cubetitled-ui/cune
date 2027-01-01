#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <vector>

static constexpr int64_t MOD = 1000000007;

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

struct Item {
    int64_t id;
    int64_t score;
    int64_t tag;
};

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 100000;
    if (n < 1) {
        n = 1;
    }
    int64_t seed = 777888999;

    std::vector<Item> items;
    items.reserve(static_cast<size_t>(n));
    for (int64_t i = 0; i < n; ++i) {
        int64_t score = next_lcg(seed) % 10000;
        int64_t tag = next_lcg(seed) % 1000;
        items.push_back(Item{i, score, tag});
    }

    std::sort(items.begin(), items.end(), [](const Item& a, const Item& b) {
        if (a.score != b.score) {
            return a.score > b.score;
        }
        return a.id < b.id;
    });

    int64_t violations = 0;
    int64_t hash = 0;
    for (size_t i = 0; i < items.size(); ++i) {
        if (i > 0) {
            const auto& prev = items[i - 1];
            const auto& cur = items[i];
            if (prev.score < cur.score || (prev.score == cur.score && prev.id > cur.id)) {
                violations += 1;
            }
        }
        const auto& it = items[i];
        int64_t val = it.id * 3 + it.score * 7 + it.tag * 13;
        hash = (hash + val * static_cast<int64_t>((i % 97) + 1)) % MOD;
    }

    const auto& first = items.front();
    const auto& mid = items[items.size() / 2];
    const auto& last = items.back();
    std::cout << "n=" << n << " violations=" << violations << " hash=" << hash
              << " first=" << first.score << ":" << first.id
              << " mid=" << mid.score << ":" << mid.id
              << " last=" << last.score << ":" << last.id << "\n";
    return 0;
}

#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <string>
#include <vector>

static constexpr int64_t MOD = 1000000007LL;

static inline int64_t next_lcg(int64_t seed) {
    return (seed * 48271LL) % 2147483647LL;
}

static std::vector<int64_t> build_lps(const std::string& pat) {
    size_t m = pat.size();
    std::vector<int64_t> lps(m, 0);
    size_t len = 0;
    size_t i = 1;
    while (i < m) {
        if (pat[i] == pat[len]) {
            len += 1;
            lps[i] = static_cast<int64_t>(len);
            i += 1;
        } else if (len != 0) {
            len = static_cast<size_t>(lps[len - 1]);
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    return lps;
}

static void kmp_search(const std::string& text, const std::string& pat, int64_t& count, int64_t& first_idx) {
    size_t n = text.size();
    size_t m = pat.size();
    std::vector<int64_t> lps = build_lps(pat);
    size_t i = 0;
    size_t j = 0;
    count = 0;
    first_idx = -1;
    while (i < n) {
        if (text[i] == pat[j]) {
            i += 1;
            j += 1;
            if (j == m) {
                if (first_idx < 0) {
                    first_idx = static_cast<int64_t>(i - j);
                }
                count += 1;
                j = static_cast<size_t>(lps[j - 1]);
            }
        } else if (j != 0) {
            j = static_cast<size_t>(lps[j - 1]);
        } else {
            i += 1;
        }
    }
}

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 2000000;
    if (n < 1) {
        n = 1;
    }
    const char* alpha = "abcd";
    int64_t seed = 998877665LL;

    std::string text;
    text.reserve(static_cast<size_t>(n));
    for (int64_t i = 0; i < n; ++i) {
        seed = next_lcg(seed);
        text.push_back(alpha[seed % 4]);
    }

    const std::vector<std::string> patterns = {
        "abacaba",
        "ababa",
        "abcab",
        "aabaab",
        "bcda",
        "dcba",
    };

    int64_t total = 0;
    int64_t first_sum = 0;
    int64_t hash = 0;
    for (size_t p = 0; p < patterns.size(); ++p) {
        int64_t cnt = 0;
        int64_t first_idx = -1;
        kmp_search(text, patterns[p], cnt, first_idx);
        total += cnt;
        if (first_idx >= 0) {
            first_sum += first_idx;
        }
        hash = (hash * 31 + cnt * 7 + (first_idx + 1)) % MOD;
    }

    std::cout << "n=" << n << " total=" << total << " first_sum=" << first_sum << " hash=" << hash << "\n";
    return 0;
}

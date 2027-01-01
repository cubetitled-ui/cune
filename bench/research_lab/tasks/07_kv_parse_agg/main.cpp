#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <string>
#include <unordered_map>
#include <vector>

static constexpr int64_t MOD = 1000000007;

static inline int64_t norm(int64_t x) {
    int64_t r = x % MOD;
    return (r < 0) ? (r + MOD) : r;
}

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

static std::string trim_str(const std::string& s) {
    size_t start = 0;
    while (start < s.size() && (s[start] == ' ' || s[start] == '\t' || s[start] == '\r' || s[start] == '\n')) {
        ++start;
    }
    size_t end = s.size();
    while (end > start && (s[end - 1] == ' ' || s[end - 1] == '\t' || s[end - 1] == '\r' || s[end - 1] == '\n')) {
        --end;
    }
    return s.substr(start, end - start);
}

static std::vector<std::string> split_char(const std::string& s, char sep) {
    std::vector<std::string> out;
    size_t start = 0;
    while (true) {
        size_t pos = s.find(sep, start);
        if (pos == std::string::npos) {
            out.push_back(s.substr(start));
            break;
        }
        out.push_back(s.substr(start, pos - start));
        start = pos + 1;
    }
    return out;
}

int main(int argc, char** argv) {
    int64_t num_lines = (argc > 1) ? std::atoll(argv[1]) : 60000;
    const int64_t num_keys = 300;
    int64_t seed = 555666777;

    std::vector<std::string> key_names;
    key_names.reserve(static_cast<size_t>(num_keys));
    for (int64_t k = 0; k < num_keys; ++k) {
        key_names.push_back("key_" + std::to_string(k));
    }

    std::vector<std::string> lines;
    lines.reserve(static_cast<size_t>(num_lines));
    for (int64_t i = 0; i < num_lines; ++i) {
        std::string line;
        for (int64_t j = 0; j < 3; ++j) {
            if (j > 0) {
                line.push_back(';');
            }
            const std::string& k = key_names[static_cast<size_t>(next_lcg(seed) % num_keys)];
            int64_t v = (next_lcg(seed) % 20000) - 5000;
            if (j == 0) {
                line += "  " + k + " , " + std::to_string(v) + " ";
            } else if (j == 1) {
                line += " " + k + "  ,  " + std::to_string(v) + " ";
            } else {
                line += " " + k + "," + std::to_string(v) + "  ";
            }
        }
        lines.push_back(std::move(line));
    }

    std::unordered_map<std::string, int64_t> sums;
    std::unordered_map<std::string, int64_t> counts;
    int64_t records = 0;
    int64_t grand_sum = 0;

    for (const auto& line : lines) {
        auto parts = split_char(line, ';');
        for (const auto& part : parts) {
            auto kv = split_char(part, ',');
            if (kv.size() == 2) {
                std::string k = trim_str(kv[0]);
                std::string vs = trim_str(kv[1]);
                int64_t v = std::stoll(vs);
                sums[k] += v;
                counts[k] += 1;
                records += 1;
                grand_sum += v;
            }
        }
    }

    std::vector<std::string> keys;
    keys.reserve(sums.size());
    for (const auto& kv : sums) {
        keys.push_back(kv.first);
    }
    std::sort(keys.begin(), keys.end());

    int64_t h = 0;
    for (const auto& k : keys) {
        int64_t sv = sums[k];
        int64_t cv = counts[k];
        int64_t term = norm(sv + cv * 7);
        h = (h * 31 + term) % MOD;
    }

    if (!keys.empty()) {
        const auto& k0 = keys[0];
        std::cout << "records=" << records << " unique=" << keys.size()
                  << " grand_sum=" << grand_sum << " hash=" << h
                  << " first=" << k0 << ":" << sums[k0] << ":" << counts[k0] << "\n";
    } else {
        std::cout << "records=0 unique=0 grand_sum=0 hash=0 first=none\n";
    }
    return 0;
}

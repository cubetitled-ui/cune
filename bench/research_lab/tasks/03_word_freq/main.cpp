#include <algorithm>
#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <string>
#include <unordered_map>
#include <vector>

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

struct WordCount {
    std::string word;
    int64_t count;
};

static std::vector<std::string> split_space(const std::string& s) {
    std::vector<std::string> out;
    size_t start = 0;
    while (true) {
        size_t pos = s.find(' ', start);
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
    int64_t num_lines = (argc > 1) ? std::atoll(argv[1]) : 10000;
    const int64_t vocab_size = 2000;
    const int64_t words_per_line = 20;
    const std::string alpha = "abcdefghijklmnopqrstuvwxyz";
    int64_t seed = 987654321;

    std::vector<std::string> vocab;
    vocab.reserve(static_cast<size_t>(vocab_size));
    for (int64_t i = 0; i < vocab_size; ++i) {
        int64_t wlen = 3 + (next_lcg(seed) % 8);
        std::string w;
        w.reserve(static_cast<size_t>(wlen));
        for (int64_t j = 0; j < wlen; ++j) {
            w.push_back(alpha[static_cast<size_t>(next_lcg(seed) % 26)]);
        }
        vocab.push_back(std::move(w));
    }

    std::vector<std::string> lines;
    lines.reserve(static_cast<size_t>(num_lines));
    for (int64_t i = 0; i < num_lines; ++i) {
        std::string line;
        for (int64_t j = 0; j < words_per_line; ++j) {
            if (j > 0) {
                line.push_back(' ');
            }
            int64_t bucket = next_lcg(seed) % 10;
            int64_t idx = 0;
            if (bucket < 7) {
                idx = next_lcg(seed) % 100;
            } else if (bucket < 9) {
                idx = 100 + (next_lcg(seed) % 400);
            } else {
                idx = 500 + (next_lcg(seed) % 1500);
            }
            line += vocab[static_cast<size_t>(idx)];
        }
        lines.push_back(std::move(line));
    }

    std::unordered_map<std::string, int64_t> counts;
    int64_t total_words = 0;
    for (const auto& line : lines) {
        auto toks = split_space(line);
        for (const auto& w : toks) {
            counts[w] += 1;
            total_words += 1;
        }
    }

    std::vector<WordCount> entries;
    entries.reserve(counts.size());
    for (const auto& kv : counts) {
        entries.push_back(WordCount{kv.first, kv.second});
    }

    std::sort(entries.begin(), entries.end(), [](const WordCount& a, const WordCount& b) {
        if (a.count != b.count) {
            return a.count > b.count;
        }
        return a.word < b.word;
    });

    size_t top_k = std::min<size_t>(10, entries.size());
    std::cout << "unique=" << entries.size() << " total=" << total_words << " top=";
    for (size_t i = 0; i < top_k; ++i) {
        if (i > 0) {
            std::cout << ",";
        }
        std::cout << entries[i].word << ":" << entries[i].count;
    }
    std::cout << "\n";
    return 0;
}

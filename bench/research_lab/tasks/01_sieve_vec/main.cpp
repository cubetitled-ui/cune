#include <cstdint>
#include <cstdlib>
#include <iostream>
#include <vector>

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 5000000;
    if (n < 2) {
        std::cout << "count=0 last=0 sum=0\n";
        return 0;
    }

    // Use uint8_t (1 byte/elem) instead of bit-packed std::vector<bool>.
    std::vector<uint8_t> is_prime;
    for (int64_t i = 0; i <= n; ++i) {
        is_prime.push_back(1);
    }
    is_prime[0] = 0;
    is_prime[1] = 0;

    for (int64_t p = 2; p * p <= n; ++p) {
        if (is_prime[p]) {
            for (int64_t m = p * p; m <= n; m += p) {
                is_prime[m] = 0;
            }
        }
    }

    std::vector<int64_t> primes;
    for (int64_t i = 2; i <= n; ++i) {
        if (is_prime[i]) {
            primes.push_back(i);
        }
    }

    int64_t sum = 0;
    for (size_t i = 0; i < primes.size(); ++i) {
        sum += primes[i];
    }
    int64_t last = primes.empty() ? 0 : primes.back();
    std::cout << "count=" << primes.size() << " last=" << last << " sum=" << sum << "\n";
    return 0;
}

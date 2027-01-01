#include <cstdint>
#include <cstdlib>
#include <iomanip>
#include <iostream>
#include <vector>

static inline int64_t next_lcg(int64_t& seed) {
    seed = (seed * 48271) % 2147483647;
    return seed;
}

int main(int argc, char** argv) {
    int64_t n = (argc > 1) ? std::atoll(argv[1]) : 384;
    if (n < 1) {
        n = 1;
    }
    const size_t nu = static_cast<size_t>(n);
    const size_t total_elems = nu * nu;
    int64_t seed = 13579135;

    std::vector<double> a(total_elems, 0.0);
    std::vector<double> b(total_elems, 0.0);
    std::vector<double> c(total_elems, 0.0);

    for (size_t i = 0; i < total_elems; ++i) {
        a[i] = static_cast<double>(next_lcg(seed) % 10000) / 10000.0;
    }
    for (size_t i = 0; i < total_elems; ++i) {
        b[i] = static_cast<double>(next_lcg(seed) % 10000) / 10000.0;
    }

    // Cache-friendly i-k-j order preserves left-to-right k summation order.
    for (size_t i = 0; i < nu; ++i) {
        size_t row_a = i * nu;
        for (size_t k = 0; k < nu; ++k) {
            double aik = a[row_a + k];
            size_t row_b = k * nu;
            for (size_t j = 0; j < nu; ++j) {
                c[row_a + j] = c[row_a + j] + aik * b[row_b + j];
            }
        }
    }

    double trace = 0.0;
    for (size_t i = 0; i < nu; ++i) {
        trace += c[i * nu + i];
    }
    double sum = 0.0;
    for (size_t i = 0; i < total_elems; ++i) {
        sum += c[i];
    }
    double corner = c[(nu - 1) * nu + (nu - 1)];

    std::cout << "n=" << n << std::fixed << std::setprecision(4)
              << " trace=" << trace << " sum=" << sum << " corner=" << corner << "\n";
    return 0;
}

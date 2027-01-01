#include <condition_variable>
#include <cstdint>
#include <cstdlib>
#include <deque>
#include <iostream>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

class Channel {
public:
    void send(int64_t value) {
        {
            std::lock_guard<std::mutex> lock(mu_);
            queue_.push_back(value);
        }
        cv_.notify_one();
    }

    int64_t recv() {
        std::unique_lock<std::mutex> lock(mu_);
        cv_.wait(lock, [this] { return !queue_.empty(); });
        int64_t v = queue_.front();
        queue_.pop_front();
        return v;
    }

private:
    std::mutex mu_;
    std::condition_variable cv_;
    std::deque<int64_t> queue_;
};

static void worker(std::shared_ptr<Channel> rx, std::shared_ptr<Channel> tx) {
    while (true) {
        int64_t v = rx->recv();
        if (v < 0) {
            tx->send(-1);
            break;
        }
        tx->send(v + 1);
    }
}

int main(int argc, char** argv) {
    constexpr int num_threads = 16;
    int64_t total_msgs = (argc > 1) ? std::atoll(argv[1]) : 200000;
    if (total_msgs < 0) {
        total_msgs = 0;
    }
    int64_t rounds = total_msgs / num_threads;

    std::vector<std::shared_ptr<Channel>> chans;
    chans.reserve(num_threads);
    for (int i = 0; i < num_threads; ++i) {
        chans.push_back(std::make_shared<Channel>());
    }

    std::vector<std::thread> workers;
    workers.reserve(num_threads - 1);
    for (int i = 0; i < num_threads - 1; ++i) {
        workers.emplace_back(worker, chans[static_cast<size_t>(i)], chans[static_cast<size_t>(i + 1)]);
    }

    int64_t token = 0;
    for (int64_t r = 0; r < rounds; ++r) {
        chans[0]->send(token);
        int64_t got = chans[num_threads - 1]->recv();
        token = got + 1;
    }
    chans[0]->send(-1);
    (void)chans[num_threads - 1]->recv();

    for (auto& t : workers) {
        t.join();
    }

    std::cout << "hops=" << token << " rounds=" << rounds << " threads=" << num_threads << "\n";
    return 0;
}

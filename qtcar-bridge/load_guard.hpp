#pragma once
// EvuiOS native QtCar bridge.
// Counts starts that did not last. If the car's interface keeps crashing with us in it, first an updated car table is
// left out, then the whole plugin: the car must stay usable without a computer. Forgotten when the car computer restarts.

#include <cstdio>
#include <cstring>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include "car_table.hpp"

namespace evuios::qtcar {

constexpr int kTriesWithUpdate = 2;
constexpr int kTriesAtAll = 5;
constexpr int kSteadyAfterSec = 30;

class LoadGuard {
public:
    // Starts in a row that ended early with this table version around; -1 when it cannot be known.
    int unfinished(unsigned table) noexcept {
        const int fd = open_file();
        if (fd < 0) return -1;
        char buf[48]{};
        const ssize_t n = ::pread(fd, buf, sizeof(buf) - 1, 0);
        ::close(fd);
        char* gap = n > 0 ? std::strchr(buf, ' ') : nullptr;
        if (!gap) return 0;
        *gap = '\0';
        unsigned long count = 0, seen = 0;
        // Another table may well be the repair.
        if (!detail::number(buf, 1000, count) || !detail::number(gap + 1, 0xFFFFFFFFUL, seen) || seen != table) return 0;
        return int(count);
    }

    bool note(int count, unsigned table) noexcept {
        const int fd = open_file();
        if (fd < 0) return false;
        char buf[48]{};
        const int n = std::snprintf(buf, sizeof(buf), "%d %u\n", count, table);
        const bool ok = ::ftruncate(fd, 0) == 0 && ::pwrite(fd, buf, size_t(n), 0) == n;
        ::close(fd);
        return ok;
    }

private:
    static int open_file() noexcept {
        char path[64]{};
        std::snprintf(path, sizeof(path), "/tmp/evuios-hub.%u", unsigned(::geteuid()));
        const int fd = ::open(path, O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK, 0600);
        if (fd < 0) return -1;
        struct stat st{};
        if (::fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_uid == ::geteuid()) return fd;
        ::close(fd);
        return -1;
    }
};

}  // namespace evuios::qtcar

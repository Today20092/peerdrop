// Test-only fault injection in the receiver child. Never fill the device.
#define _GNU_SOURCE
#include <errno.h>
#include <unistd.h>
#include <sys/syscall.h>

ssize_t pwrite64(int fd, const void *buf, size_t size, off64_t offset) {
    if (offset >= 16 * 1024 * 1024 && access("quota", F_OK) == 0) {
        errno = EDQUOT;
        return -1;
    }
    return syscall(SYS_pwrite64, fd, buf, size, offset);
}

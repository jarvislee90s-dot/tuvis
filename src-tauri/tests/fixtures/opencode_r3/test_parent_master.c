/* macOS 单独编译此夹具。仅替换 libproc 读数，生产源码不设置测试开关。 */
#include <assert.h>
#include <stdio.h>
#include <libproc.h>

static int fixture_info(int, int, uint64_t, void *, int);
static int fixture_fd(int, int, int, void *, int);
#define proc_pidinfo fixture_info
#define proc_pidfdinfo fixture_fd
#include "../../../src/services/opencode_native/macos_libproc.c"

enum scenario {
    BASE, GONE_BEFORE, GONE_AFTER, MISSING_MASTER, DENIED, NO_ERRNO, NEGATIVE,
    SHORT, TRUNCATED, PARTIAL_LIST, OTHER_MASTER, FINAL_GONE, FINAL_PATH,
    FINAL_DEVICE, PARENT_CHANGED, PARENT_NEWER
};
static enum scenario scenario;
static int reads;
static dev_t master_device;

static int fixture_info(int pid, int flavor, uint64_t arg, void *buf, int size) {
    assert(pid == 42 && arg == 0);
    if (flavor == PROC_PIDTBSDINFO) {
        struct proc_bsdinfo *parent = buf;
        assert(size == sizeof(*parent));
        parent->pbi_start_tvsec = scenario == PARENT_NEWER ? 4 :
            (scenario == PARENT_CHANGED && reads > 0 ? 2 : 1);
        ++reads;
        return size;
    }
    assert(flavor == PROC_PIDLISTFDS);
    if (scenario == TRUNCATED) return size;
    struct proc_fdinfo *list = buf;
    for (int i = 0; i < 3; ++i) {
        list[i].proc_fd = i + 4;
        list[i].proc_fdtype = PROX_FDTYPE_VNODE;
    }
    errno = EBADF; /* 检查调用者不会使用上次调用遗留的 errno。 */
    return 3 * sizeof(*list) - (scenario == PARTIAL_LIST);
}

static int fixture_fd(int pid, int fd, int flavor, void *buf, int size) {
    assert(pid == 42 && fd >= 4 && fd <= 6);
    if (flavor == PROC_PIDFDVNODEINFO) {
        if ((fd == 4 && scenario == GONE_BEFORE) || (fd == 6 && scenario == GONE_AFTER)
            || (fd == 5 && scenario == MISSING_MASTER)) {
            errno = EBADF;
            return 0;
        }
        if (fd == 4) {
            if (scenario == NO_ERRNO) return 0;
            if (scenario == DENIED) { errno = EACCES; return 0; }
            if (scenario == NEGATIVE) { errno = EBADF; return -1; }
            if (scenario == SHORT) { errno = EBADF; return size - 1; }
        }
        struct vnode_fdinfo *info = buf;
        assert(size == sizeof(*info));
        info->pvi.vi_stat.vst_mode = fd == 5 ? S_IFCHR : S_IFREG;
        info->pvi.vi_stat.vst_rdev = master_device + (scenario == OTHER_MASTER);
        return size;
    }
    assert(flavor == PROC_PIDFDVNODEPATHINFO && fd == 5);
    if (scenario == FINAL_GONE) { errno = EBADF; return 0; }
    struct vnode_fdinfowithpath *final = buf;
    assert(size == sizeof(*final));
    final->pvip.vip_vi.vi_stat.vst_mode = S_IFCHR;
    final->pvip.vip_vi.vi_stat.vst_rdev = master_device + (scenario == FINAL_DEVICE);
    strcpy(final->pvip.vip_path, scenario == FINAL_PATH ? "/dev/ptmx2" : "/dev/ptmx");
    return size;
}

int main(void) {
    struct stat ptmx;
    assert(lstat("/dev/ptmx", &ptmx) == 0);
    master_device = makedev(major(ptmx.st_rdev), 7);
    int failures = 0;
    for (scenario = BASE; scenario <= PARENT_NEWER; ++scenario) {
        reads = 0;
        int expected = scenario == BASE || scenario == GONE_BEFORE || scenario == GONE_AFTER;
        int actual = parent_holds_master(42, 3000000, makedev(16, 7));
        if (actual != expected) {
            fprintf(stderr, "case %d expected %d got %d\n", scenario, expected, actual);
            ++failures;
        }
    }
    printf("parent master cases=%d failures=%d\n", PARENT_NEWER + 1, failures);
    return failures != 0;
}

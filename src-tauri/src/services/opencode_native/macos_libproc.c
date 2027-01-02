/*
 * OpenCode macOS 原生归属薄 C 封装。
 *
 * 设计约束：
 * - 直接引用 macOS SDK 官方头文件（<libproc.h> / <sys/proc_info.h> / <sys/sysctl.h>），
 *   彻底规避 libc 0.2.186 缺失 PROC_PIDFDSOCKETINFO / struct socket_fdinfo 的定义问题。
 * - 不包含任何业务状态机，仅提供最小清晰 C ABI 与明确错误码，供 Rust 侧 fail-closed 消费。
 */

#include <arpa/inet.h>
#include <errno.h>
#include <libproc.h>
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/proc.h>
#include <sys/proc_info.h>
#include <sys/stat.h>
#include <sys/sysctl.h>
#include <unistd.h>

/* 统一返回状态码（须与 macos_process.rs / macos_tcp_table.rs 保持一致）。 */
#define TUVIS_STATUS_OK           0
#define TUVIS_STATUS_NO_SUCH_PROC 1
#define TUVIS_STATUS_PERMISSION   2
#define TUVIS_STATUS_TRUNCATED    3
#define TUVIS_STATUS_READ_FAILURE 4
#define TUVIS_STATUS_INVALID_ARG  5

/* FD 缓冲区最大字节上限与重试次数，防止异常返回值导致过度分配；12 次翻倍可覆盖到上限。 */
#define TUVIS_MAX_FD_BUFFER_BYTES (16U * 1024U * 1024U)
#define TUVIS_FD_RETRY_LIMIT      12

typedef struct TuvisTcpRow {
    uint8_t family;          /* 4 = IPv4, 6 = IPv6 */
    uint8_t state;           /* TSI_S_LISTEN(1) / TSI_S_ESTABLISHED(4) */
    uint16_t local_port;     /* 主机字节序 */
    uint16_t remote_port;    /* 主机字节序 */
    uint16_t reserved;
    uint8_t local_addr[16];  /* IPv4 占前 4 字节（网络序），IPv6 占 16 字节（网络序） */
    uint8_t remote_addr[16]; /* 同上 */
} TuvisTcpRow;

static int32_t map_errno(int err) {
    if (err == ESRCH || err == ENOENT) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }
    if (err == EPERM || err == EACCES) {
        return TUVIS_STATUS_PERMISSION;
    }
    return TUVIS_STATUS_READ_FAILURE;
}

/*
 * 读取指定进程的微秒级创建时间戳（pbi_start_tvsec * 1_000_000 + pbi_start_tvusec）。
 * 僵尸进程（SZOMB）视为不可存活，返回 TUVIS_STATUS_NO_SUCH_PROC。
 */
static int32_t read_bsdinfo(uint32_t pid, struct proc_bsdinfo *out, uint64_t *out_creation_us) {
    if (out_creation_us == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    *out_creation_us = 0;
    if (pid == 0 || pid > (uint32_t)INT32_MAX) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }

    struct proc_bsdinfo info;
    memset(&info, 0, sizeof(info));
    errno = 0;
    int ret = proc_pidinfo((int)pid, PROC_PIDTBSDINFO, 0, &info, (int)sizeof(info));
    if (ret <= 0) {
        return map_errno(errno);
    }
    if (ret != (int)sizeof(info)) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    if (info.pbi_status == SZOMB) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }
    if (info.pbi_start_tvsec == 0 && info.pbi_start_tvusec == 0) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    if (info.pbi_start_tvusec >= 1000000ULL) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    if (info.pbi_start_tvsec > UINT64_MAX / 1000000ULL) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    uint64_t base = info.pbi_start_tvsec * 1000000ULL;
    if (info.pbi_start_tvusec > UINT64_MAX - base) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    *out_creation_us = base + info.pbi_start_tvusec;
    *out = info;
    return TUVIS_STATUS_OK;
}

int32_t tuvis_proc_creation_us(uint32_t pid, uint64_t *out_creation_us) {
    struct proc_bsdinfo info;
    return read_bsdinfo(pid, &info, out_creation_us);
}

/* 只查目标会话的宿主，截断、读取失败、缺席都不能证明 master 存续。
 * 不枚举全机，不输出宿主路径，不能把其他 pane 的 master 算进来。 */
static uint8_t parent_holds_master(uint32_t parent_pid, uint64_t child_creation, uint32_t tdev) {
    if (parent_pid <= 1 || tdev == UINT32_MAX) {
        return 0;
    }
    struct proc_bsdinfo parent;
    uint64_t start, end;
    struct stat ptmx;
    if (read_bsdinfo(parent_pid, &parent, &start) != TUVIS_STATUS_OK ||
        start > child_creation || lstat("/dev/ptmx", &ptmx) != 0 || !S_ISCHR(ptmx.st_mode)) {
        return 0;
    }

    /* 只取一次，至多 1024 个 fd，保留一个完整槽位判断截断。 */
    struct proc_fdinfo fds[1025];
    int bytes = proc_pidinfo((int)parent_pid, PROC_PIDLISTFDS, 0, fds, sizeof(fds));
    if (bytes <= 0 || (size_t)bytes >= sizeof(fds) || (size_t)bytes % sizeof(fds[0]) != 0) {
        return 0;
    }
    int master = -1;
    for (size_t i = 0; i < (size_t)bytes / sizeof(fds[0]); ++i) {
        if (fds[i].proc_fdtype != PROX_FDTYPE_VNODE) {
            continue;
        }
        struct vnode_fdinfo info = {0};
        errno = 0;
        int n = proc_pidfdinfo((int)parent_pid, fds[i].proc_fd, PROC_PIDFDVNODEINFO,
                               &info, sizeof(info));
        /* 这里只证明指定 master 存在。枚举后消失的 fd 不能作证，也不否定
         * 另一完整命中且经路径、设备号和宿主代际复核的 master。 */
        if (n == 0 && errno == EBADF) {
            continue;
        }
        if (n != sizeof(info)) {
            return 0;
        }
        const struct vinfo_stat *st = &info.pvi.vi_stat;
        if (S_ISCHR(st->vst_mode) && major(st->vst_rdev) == major(ptmx.st_rdev) &&
            minor(st->vst_rdev) == minor(tdev)) {
            master = fds[i].proc_fd;
        }
    }
    if (master < 0) {
        return 0;
    }
    /* 只对命中的候选复读完整 vnode 和路径，绝不输出宿主文件名或描述符。 */
    struct vnode_fdinfowithpath final = {0};
    int n = proc_pidfdinfo((int)parent_pid, master, PROC_PIDFDVNODEPATHINFO, &final, sizeof(final));
    const struct vinfo_stat *st = &final.pvip.vip_vi.vi_stat;
    return n == sizeof(final) && S_ISCHR(st->vst_mode) &&
           major(st->vst_rdev) == major(ptmx.st_rdev) && minor(st->vst_rdev) == minor(tdev) &&
           memcmp(final.pvip.vip_path, "/dev/ptmx", sizeof("/dev/ptmx")) == 0 &&
           read_bsdinfo(parent_pid, &parent, &end) == TUVIS_STATUS_OK && start == end;
}

/* Terminal.app 的 login 可能以 root 有效身份运行，libproc 拒读时只查询
 * getsid 指定的单个首进程。两次快照均须独立证明身份、代际和控制终端。 */
static uint8_t read_kernel_leader(pid_t sid, uint32_t tdev, uint32_t *parent, uint64_t *start) {
    int mib[] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, sid};
    struct kinfo_proc info = {0};
    size_t len = sizeof(info);
    const int required = EPROC_SLEADER | EPROC_CTTY;
    if (sysctl(mib, 4, &info, &len, NULL, 0) != 0 || len != sizeof(info) ||
        info.kp_proc.p_pid != sid || info.kp_proc.p_stat == SZOMB ||
        info.kp_eproc.e_ppid <= 1 || (info.kp_eproc.e_flag & required) != required ||
        (uint32_t)info.kp_eproc.e_tdev != tdev) {
        return 0;
    }
    struct timeval born = info.kp_proc.p_starttime;
    if (born.tv_sec <= 0 || born.tv_usec < 0 || born.tv_usec >= 1000000 ||
        (uint64_t)born.tv_sec > (UINT64_MAX - (uint64_t)born.tv_usec) / 1000000ULL) {
        return 0;
    }
    *start = (uint64_t)born.tv_sec * 1000000ULL + (uint64_t)born.tv_usec;
    *parent = (uint32_t)info.kp_eproc.e_ppid;
    return 1;
}

/* 会话首进程与普通子进程都可能在 master 关闭后持有完整的从端。
 * 只认同一会话、同一控制终端的 session leader 及其直接父宿主。 */
static uint8_t session_holds_master(uint32_t pid, uint64_t creation, uint32_t tdev) {
    pid_t sid = getsid((pid_t)pid);
    if (sid <= 1 || tdev == UINT32_MAX) {
        return 0;
    }
    struct proc_bsdinfo leader, final;
    uint64_t start, end;
    int32_t status = read_bsdinfo((uint32_t)sid, &leader, &start);
    if (status == TUVIS_STATUS_PERMISSION) {
        uint32_t parent, final_parent;
        return read_kernel_leader(sid, tdev, &parent, &start) && start <= creation &&
               parent_holds_master(parent, start, tdev) && getsid((pid_t)pid) == sid &&
               read_kernel_leader(sid, tdev, &final_parent, &end) &&
               parent == final_parent && start == end;
    }
    if (status != TUVIS_STATUS_OK || leader.pbi_pid != (uint32_t)sid || start > creation ||
        !(leader.pbi_flags & PROC_FLAG_SLEADER) || !(leader.pbi_flags & PROC_FLAG_CTTY) ||
        leader.e_tdev != tdev || !parent_holds_master(leader.pbi_ppid, start, tdev)) {
        return 0;
    }
    return getsid((pid_t)pid) == sid &&
           read_bsdinfo((uint32_t)sid, &final, &end) == TUVIS_STATUS_OK && start == end &&
           final.pbi_pid == (uint32_t)sid && leader.pbi_ppid == final.pbi_ppid &&
           final.e_tdev == tdev &&
           (final.pbi_flags & PROC_FLAG_CTTY) && (final.pbi_flags & PROC_FLAG_SLEADER);
}

typedef struct TuvisTerminalFacts {
    uint64_t creation_us;
    uint32_t parent_pid;
    uint8_t ctty;
    uint8_t controlt;
    uint8_t has_device;
    uint8_t matching_fds;
    uint8_t revoked_fds;
    uint8_t matching_master;
} TuvisTerminalFacts;

int32_t tuvis_proc_terminal_facts(uint32_t pid, TuvisTerminalFacts *out) {
    if (out == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    memset(out, 0, sizeof(*out));
    struct proc_bsdinfo before, after;
    int32_t status = read_bsdinfo(pid, &before, &out->creation_us);
    if (status != TUVIS_STATUS_OK) {
        return status;
    }
    out->parent_pid = before.pbi_ppid;
    out->ctty = !!(before.pbi_flags & PROC_FLAG_CTTY);
    out->controlt = !!(before.pbi_flags & PROC_FLAG_CONTROLT);
    out->has_device = before.e_tdev != UINT32_MAX;
    for (int fd = 0; fd < 3; ++fd) {
        struct vnode_fdinfo info = {0};
        errno = 0;
        int n = proc_pidfdinfo((int)pid, fd, PROC_PIDFDVNODEINFO, &info, sizeof(info));
        if (n == sizeof(info)) {
            const struct vinfo_stat *stat = &info.pvi.vi_stat;
            if (S_ISCHR(stat->vst_mode) && stat->vst_rdev == before.e_tdev) {
                out->matching_fds++;
            }
        } else if (n <= 0 && errno == ENOENT) {
            out->revoked_fds++;
        } else {
            /* 重定向到管道、权限不足、短读都不能当作终端撤销。 */
            return TUVIS_STATUS_READ_FAILURE;
        }
    }
    if (out->ctty && out->has_device && out->matching_fds == 3) {
        out->matching_master = session_holds_master(pid, out->creation_us, before.e_tdev);
    }
    uint64_t creation_us;
    status = read_bsdinfo(pid, &after, &creation_us);
    if (status != TUVIS_STATUS_OK) {
        return status;
    }
    if (out->creation_us != creation_us || before.pbi_ppid != after.pbi_ppid ||
        before.e_tdev != after.e_tdev ||
        ((before.pbi_flags ^ after.pbi_flags) & (PROC_FLAG_CTTY | PROC_FLAG_CONTROLT))) {
        return TUVIS_STATUS_READ_FAILURE;
    }
    return TUVIS_STATUS_OK;
}

/*
 * 读取指定进程的真实可执行文件路径（UTF-8 / 原始路径字节，保证 NUL 结尾）。
 */
int32_t tuvis_proc_executable_path(uint32_t pid, char *buf, uint32_t buf_len) {
    if (buf == NULL || buf_len == 0) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    buf[0] = '\0';
    if (pid == 0 || pid > (uint32_t)INT32_MAX) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }

    errno = 0;
    int ret = proc_pidpath((int)pid, buf, buf_len);
    if (ret <= 0) {
        int err = errno;
        if (err == ENOMEM) {
            return TUVIS_STATUS_TRUNCATED;
        }
        return map_errno(err);
    }
    if ((uint32_t)ret >= buf_len) {
        return TUVIS_STATUS_TRUNCATED;
    }
    buf[ret] = '\0';
    return TUVIS_STATUS_OK;
}

/*
 * 通过 sysctl([CTL_KERN, KERN_PROCARGS2, pid]) 读取原始命令行缓冲。
 * 当 buf == NULL && cap == 0 时仅查询所需字节数；缓冲不足返回 TUVIS_STATUS_TRUNCATED。
 */
int32_t tuvis_proc_argv_raw(uint32_t pid, uint8_t *buf, uint32_t cap, uint32_t *out_len) {
    if (out_len == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    *out_len = 0;
    if (cap > 0 && buf == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    if (pid == 0 || pid > (uint32_t)INT32_MAX) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }

    int mib[3] = {CTL_KERN, KERN_PROCARGS2, (int)pid};
    size_t size = (size_t)cap;
    errno = 0;
    int rc = sysctl(mib, 3, (cap == 0) ? NULL : buf, &size, NULL, 0);
    if (rc != 0) {
        int err = errno;
        if (err == ENOMEM) {
            return TUVIS_STATUS_TRUNCATED;
        }
        return map_errno(err);
    }
    if (size > (size_t)UINT32_MAX) {
        return TUVIS_STATUS_TRUNCATED;
    }
    if (cap > 0 && size > (size_t)cap) {
        return TUVIS_STATUS_TRUNCATED;
    }
    *out_len = (uint32_t)size;
    return TUVIS_STATUS_OK;
}

/*
 * 枚举系统全部 PID。
 * - cap == 0：仅查询估算数量写入 out_count。
 * - cap > 0：若返回个数 >= cap，置 out_truncated = 1 并返回 TUVIS_STATUS_OK，由调用方扩容重试。
 */
int32_t tuvis_proc_list_all_pids(
    uint32_t *buf,
    uint32_t cap,
    uint32_t *out_count,
    uint32_t *out_truncated
) {
    if (out_count == NULL || out_truncated == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    *out_count = 0;
    *out_truncated = 0;

    if (cap == 0) {
        errno = 0;
        int estimated = proc_listallpids(NULL, 0);
        if (estimated < 0) {
            return map_errno(errno);
        }
        *out_count = (uint32_t)estimated;
        return TUVIS_STATUS_OK;
    }

    if (buf == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    if (cap > (uint32_t)((size_t)INT32_MAX / sizeof(pid_t))) {
        return TUVIS_STATUS_INVALID_ARG;
    }

    int bytes = (int)((size_t)cap * sizeof(pid_t));
    pid_t *tmp = (pid_t *)malloc((size_t)bytes);
    if (tmp == NULL) {
        return TUVIS_STATUS_READ_FAILURE;
    }

    errno = 0;
    int count = proc_listallpids(tmp, bytes);
    if (count < 0) {
        int err = errno;
        free(tmp);
        return map_errno(err);
    }

    uint32_t copied = 0;
    uint32_t limit = (uint32_t)count;
    if (limit >= cap) {
        *out_truncated = 1;
        limit = cap;
    }
    for (uint32_t i = 0; i < limit; i++) {
        if (tmp[i] > 0) {
            buf[copied++] = (uint32_t)tmp[i];
        }
    }
    free(tmp);
    *out_count = copied;
    return TUVIS_STATUS_OK;
}

/*
 * 枚举指定进程的全部 IPv4/IPv6 TCP LISTEN 与 ESTABLISHED 套接字。
 * - PROC_PIDLISTFDS 缓冲不足时会内部扩容重试（最多 TUVIS_FD_RETRY_LIMIT 次），仍不足则置 out_truncated = 1。
 * - 当写出条目数达到 cap（n >= cap）时立即置 out_truncated = 1，由调用方扩容重试。
 * - 任一 socket FD 查询失败且 errno != EBADF && errno != ENOENT && errno != ENOTSOCK 时累加 out_fd_errors。
 */
int32_t tuvis_proc_list_tcp_sockets(
    uint32_t pid,
    TuvisTcpRow *buf,
    uint32_t cap,
    uint32_t *out_count,
    uint32_t *out_truncated,
    uint32_t *out_fd_errors
) {
    if (out_count == NULL || out_truncated == NULL || out_fd_errors == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    *out_count = 0;
    *out_truncated = 0;
    *out_fd_errors = 0;

    if (cap > 0 && buf == NULL) {
        return TUVIS_STATUS_INVALID_ARG;
    }
    if (pid == 0 || pid > (uint32_t)INT32_MAX) {
        return TUVIS_STATUS_NO_SUCH_PROC;
    }

    errno = 0;
    int est_bytes = proc_pidinfo((int)pid, PROC_PIDLISTFDS, 0, NULL, 0);
    if (est_bytes <= 0) {
        int err = errno;
        if (err != 0) {
            return map_errno(err);
        }
        return TUVIS_STATUS_OK;
    }

    size_t fd_size = sizeof(struct proc_fdinfo);
    size_t max_aligned = (TUVIS_MAX_FD_BUFFER_BYTES / fd_size) * fd_size;
    if (max_aligned > (size_t)INT32_MAX) {
        max_aligned = ((size_t)INT32_MAX / fd_size) * fd_size;
    }
    size_t alloc_bytes = (size_t)est_bytes + (64U * fd_size);
    if ((size_t)est_bytes > max_aligned || alloc_bytes > max_aligned) {
        alloc_bytes = max_aligned;
    } else {
        /* 向上对齐到 fd_size 整数倍，确保完整性余量判定精确。 */
        size_t rem = alloc_bytes % fd_size;
        if (rem != 0) {
            size_t pad = fd_size - rem;
            alloc_bytes = (alloc_bytes > max_aligned - pad) ? max_aligned : (alloc_bytes + pad);
        }
    }

    struct proc_fdinfo *fds = NULL;
    int actual_bytes = 0;
    int fd_complete = 0;

    for (int attempt = 0; attempt < TUVIS_FD_RETRY_LIMIT; attempt++) {
        free(fds);
        fds = (struct proc_fdinfo *)malloc(alloc_bytes);
        if (fds == NULL) {
            return TUVIS_STATUS_READ_FAILURE;
        }
        errno = 0;
        actual_bytes = proc_pidinfo((int)pid, PROC_PIDLISTFDS, 0, fds, (int)alloc_bytes);
        if (actual_bytes <= 0) {
            int err = errno;
            if (err != 0) {
                free(fds);
                return map_errno(err);
            }
            fd_complete = 1;
            break;
        }
        /* 至少保留一个完整 struct proc_fdinfo 余量才视为未截断。 */
        if ((size_t)actual_bytes + fd_size <= alloc_bytes) {
            fd_complete = 1;
            break;
        }
        if (alloc_bytes >= max_aligned) {
            break;
        }
        if (alloc_bytes > max_aligned / 2U) {
            alloc_bytes = max_aligned;
        } else {
            alloc_bytes *= 2U;
        }
    }

    if (!fd_complete) {
        free(fds);
        *out_truncated = 1;
        return TUVIS_STATUS_OK;
    }

    size_t fd_count = (size_t)actual_bytes / fd_size;
    uint32_t out_n = 0;
    uint32_t fd_errors = 0;

    for (size_t i = 0; i < fd_count; i++) {
        if (fds[i].proc_fdtype != PROX_FDTYPE_SOCKET) {
            continue;
        }
        struct socket_fdinfo si;
        memset(&si, 0, sizeof(si));
        errno = 0;
        int sret = proc_pidfdinfo(
            (int)pid,
            fds[i].proc_fd,
            PROC_PIDFDSOCKETINFO,
            &si,
            (int)sizeof(si)
        );
        if (sret <= 0) {
            int err = errno;
            /* EBADF/ENOENT/ENOTSOCK 通常表示并发关闭或 FD 复用为非 socket；其余错误（如 EPERM）必须显式计入。 */
            if (err != EBADF && err != ENOENT && err != ENOTSOCK) {
                fd_errors++;
            }
            continue;
        }
        if (sret != (int)sizeof(si)) {
            fd_errors++;
            continue;
        }
        if (si.psi.soi_kind != SOCKINFO_TCP) {
            continue;
        }
        int family = si.psi.soi_family;
        if (family != AF_INET && family != AF_INET6) {
            continue;
        }
        int tcp_state = si.psi.soi_proto.pri_tcp.tcpsi_state;
        if (tcp_state != TSI_S_LISTEN && tcp_state != TSI_S_ESTABLISHED) {
            continue;
        }

        if (out_n >= cap) {
            *out_truncated = 1;
            break;
        }

        const struct in_sockinfo *insi = &si.psi.soi_proto.pri_tcp.tcpsi_ini;
        TuvisTcpRow row;
        memset(&row, 0, sizeof(row));
        row.state = (uint8_t)tcp_state;
        /* XNU in_sockinfo 的 insi_lport / insi_fport 低 16 位为网络字节序。 */
        row.local_port = ntohs((uint16_t)(insi->insi_lport & 0xffff));
        row.remote_port = ntohs((uint16_t)(insi->insi_fport & 0xffff));

        if (family == AF_INET || insi->insi_vflag == INI_IPV4) {
            row.family = 4;
            memcpy(row.local_addr, &insi->insi_laddr.ina_46.i46a_addr4, 4);
            memcpy(row.remote_addr, &insi->insi_faddr.ina_46.i46a_addr4, 4);
        } else {
            row.family = 6;
            memcpy(row.local_addr, &insi->insi_laddr.ina_6, 16);
            memcpy(row.remote_addr, &insi->insi_faddr.ina_6, 16);
        }

        buf[out_n++] = row;
    }

    free(fds);
    *out_count = out_n;
    *out_fd_errors = fd_errors;
    return TUVIS_STATUS_OK;
}

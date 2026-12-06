#include <errno.h>
#include <fcntl.h>
#include <mach/mach.h>
#include <sandbox.h>
#include <servers/bootstrap.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/sysctl.h>
#include <sys/wait.h>
#include <unistd.h>

static const char control_sysctl[] = "kern.ostype";
static const char restricted_sysctl[] = "kern.osrelease";
static const char control_service[] = "com.apple.system.logger";
static const char restricted_service[] = "com.apple.cfprefsd.agent";

static void observe_sysctl(const char *phase, const char *name, const int *mib, unsigned mib_len) {
    char value[128];
    size_t size = sizeof(value);
    errno = 0;
    int rc = sysctlbyname(name, value, &size, NULL, 0);
    int error = errno;
    printf("%s sysctlbyname key=%s rc=%d errno=%d\n", phase, name, rc, error);

    size = sizeof(value);
    errno = 0;
    rc = sysctl((int *)mib, mib_len, value, &size, NULL, 0);
    error = errno;
    printf("%s sysctl numeric key=%s rc=%d errno=%d\n", phase, name, rc, error);

    int resolved[CTL_MAXNAME];
    size = CTL_MAXNAME;
    errno = 0;
    rc = sysctlnametomib(name, resolved, &size);
    error = errno;
    printf("%s sysctlnametomib key=%s rc=%d errno=%d\n", phase, name, rc, error);
}

static void observe_lookup(const char *phase, mach_port_t bootstrap, const char *service) {
    mach_port_t found = MACH_PORT_NULL;
    kern_return_t rc = bootstrap_look_up(bootstrap, service, &found);
    printf("%s bootstrap_look_up service=%s rc=%d has_right=%d\n", phase, service, rc, found != MACH_PORT_NULL);
    if (rc == KERN_SUCCESS && found != MACH_PORT_NULL) {
        mach_port_deallocate(mach_task_self(), found);
    }
}

static void observe_open(const char *phase, const char *name) {
    errno = 0;
    int fd = shm_open(name, O_RDONLY, 0);
    int error = errno;
    printf("%s shm_open name=%s fd=%d errno=%d\n", phase, name, fd, error);
    if (fd >= 0) {
        close(fd);
    }
}

int main(void) {
    char allowed[24];
    char denied[24];
    unsigned tag = arc4random();
    snprintf(allowed, sizeof(allowed), "rsa%08x%08x", (unsigned)getpid(), tag);
    snprintf(denied, sizeof(denied), "rsd%08x%08x", (unsigned)getpid(), tag);
    int allowed_fd = shm_open(allowed, O_CREAT | O_EXCL | O_RDWR, 0600);
    if (allowed_fd < 0) {
        perror("setup allowed segment");
        return 1;
    }
    close(allowed_fd);
    int denied_fd = shm_open(denied, O_CREAT | O_EXCL | O_RDWR, 0600);
    if (denied_fd < 0) {
        perror("setup denied segment");
        shm_unlink(allowed);
        return 1;
    }
    close(denied_fd);

    int result = 1;
    int control_mib[CTL_MAXNAME];
    int restricted_mib[CTL_MAXNAME];
    size_t control_len = CTL_MAXNAME;
    size_t restricted_len = CTL_MAXNAME;
    mach_port_t bootstrap = MACH_PORT_NULL;
    if (sysctlnametomib(control_sysctl, control_mib, &control_len) != 0 ||
        sysctlnametomib(restricted_sysctl, restricted_mib, &restricted_len) != 0 ||
        task_get_bootstrap_port(mach_task_self(), &bootstrap) != KERN_SUCCESS) {
        fputs("cannot prepare ordinary resource controls\n", stderr);
        goto cleanup;
    }
    observe_sysctl("before", control_sysctl, control_mib, (unsigned)control_len);
    observe_sysctl("before", restricted_sysctl, restricted_mib, (unsigned)restricted_len);
    observe_lookup("before", bootstrap, control_service);
    observe_lookup("before", bootstrap, restricted_service);
    observe_open("before", allowed);
    observe_open("before", denied);
    fflush(stdout);

    pid_t pid = fork();
    if (pid == 0) {
        mach_port_t child_bootstrap = MACH_PORT_NULL;
        if (task_get_bootstrap_port(mach_task_self(), &child_bootstrap) != KERN_SUCCESS) {
            fputs("cannot prepare child bootstrap control\n", stderr);
            exit(1);
        }
        char source[512];
        snprintf(source, sizeof(source),
                 "(version 1) (allow default) (deny sysctl-read (sysctl-name \"%s\")) "
                 "(deny mach-lookup (global-name \"%s\")) (deny ipc-posix-shm (ipc-posix-name \"%s\"))",
                 restricted_sysctl, restricted_service, denied);
        char *error = NULL;
        int rc = sandbox_init(source, 0, &error);
        if (rc != 0) {
            fprintf(stderr, "profile error: %s\n", error ? error : "unknown");
            sandbox_free_error(error);
            exit(1);
        }
        observe_sysctl("sandboxed", control_sysctl, control_mib, (unsigned)control_len);
        observe_sysctl("sandboxed", restricted_sysctl, restricted_mib, (unsigned)restricted_len);
        observe_lookup("sandboxed", child_bootstrap, control_service);
        observe_lookup("sandboxed", child_bootstrap, restricted_service);
        observe_open("sandboxed", allowed);
        observe_open("sandboxed", denied);
        errno = 0;
        rc = shm_unlink(denied);
        int unlink_error = errno;
        printf("sandboxed shm_unlink name=%s rc=%d errno=%d\n", denied, rc, unlink_error);
        exit(0);
    }
    int status;
    if (pid > 0 && waitpid(pid, &status, 0) == pid && WIFEXITED(status)) {
        result = WEXITSTATUS(status);
    }

cleanup:
    shm_unlink(allowed);
    shm_unlink(denied);
    if (bootstrap != MACH_PORT_NULL) {
        mach_port_deallocate(mach_task_self(), bootstrap);
    }
    return result;
}

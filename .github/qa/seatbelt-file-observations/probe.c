/* Observe sandbox behavior on two files created by the test's parent. */
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

extern int sandbox_init_with_parameters(const char *, uint64_t, const char *const *, char **);
extern void sandbox_free_error(char *);

static void observation(const char *action, int success, int saved_errno) {
    printf("%s %s errno=%d\n", action, success ? "ok" : "denied", success ? 0 : saved_errno);
}

static char *source_text(const char *path) {
    FILE *f = fopen(path, "rb");
    if (!f || fseek(f, 0, SEEK_END)) return NULL;
    long length = ftell(f);
    if (length <= 0 || fseek(f, 0, SEEK_SET)) return NULL;
    char *result = malloc((size_t)length + 1);
    if (!result || fread(result, 1, (size_t)length, f) != (size_t)length) return NULL;
    result[length] = 0;
    fclose(f);
    return result;
}

int main(int argc, char **argv) {
    if (argc != 6) return 2;
    char *profile = source_text(argv[1]);
    char *root = realpath(argv[2], NULL);
    char *allowed = realpath(argv[3], NULL);
    char *outside = realpath(argv[4], NULL);
    char *executable = realpath(argv[0], NULL);
    if (!profile || !root || !allowed || !outside || !executable) return 3;
    int inherited = open(outside, O_RDONLY);
    if (inherited < 0) return 4;
    char current[32], parent[32];
    snprintf(current, sizeof current, "%d", getpid());
    snprintf(parent, sizeof parent, "%d", getppid());
    const char *parameters[] = {
        "ALLOW_DIR", root, "OTHER_PATH", outside,
        "CURRENT_PID", current, "BROWSER_PID", parent,
        "BUNDLE_PATH", root, "BUNDLE_VERSION_PATH", root,
        "USER_HOMEDIR_AS_LITERAL", argv[5], "BUNDLE_ID", "org.example.rosemary-qa",
        "DARWIN_USER_TEMP_DIR", root, "DARWIN_USER_DIR", root, "DARWIN_USER_CACHE_DIR", root,
        "EXECUTABLE_PATH", executable, "LOG_FILE_PATH", "",
        "OS_VERSION", "1507", "FILTER_SYSCALLS", "FALSE", "FILTER_SYSCALLS_DEBUG", "FALSE",
        "DISABLE_SANDBOX_DENIAL_LOGGING", "TRUE", "ENABLE_LOGGING", "FALSE",
        "NETWORK_SERVICE_STORAGE_PATHS_COUNT", "1", "NETWORK_SERVICE_STORAGE_PATH_0", root,
        "ELCAP_OR_LATER", "TRUE", "MACOS_1013", "FALSE", "FIELD_TRIAL_SERVER_NAME", "org.example.rosemary-qa.port",
        NULL
    };
    setvbuf(stdout, NULL, _IONBF, 0);
    char *error = NULL;
    int rc = sandbox_init_with_parameters(profile, 0, parameters, &error);
    int apply_errno = errno;
    printf("apply=%d errno=%d error=%s\n", rc, rc == 0 ? 0 : apply_errno, error ? error : "-");
    if (error) sandbox_free_error(error);
    if (rc) return 1;
    char ch;
    struct stat s;
    int fd = open(allowed, O_RDONLY);
    observation("open.allowed", fd >= 0, errno);
    if (fd >= 0) {
        ssize_t n = read(fd, &ch, 1);
        observation("read.allowed", n == 1, errno);
        close(fd);
    }
    fd = open(outside, O_RDONLY);
    observation("open.outside", fd >= 0, errno);
    if (fd >= 0) close(fd);
    int status = stat(outside, &s);
    observation("stat.outside", status == 0, errno);
    status = fstat(inherited, &s);
    observation("fstat.preopened", status == 0, errno);
    ssize_t n = read(inherited, &ch, 1);
    observation("read.preopened", n == 1, errno);
    fd = open(allowed, O_WRONLY);
    observation("open.write.allowed", fd >= 0, errno);
    if (fd >= 0) close(fd);
    fd = open(outside, O_WRONLY);
    observation("open.write.outside", fd >= 0, errno);
    if (fd >= 0) close(fd);
    return 0;
}

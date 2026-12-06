typedef void *spawnattr_t;
typedef void *actions_t;
extern int open(const char *,int,...),dup2(int,int),close(int),waitpid(int,int *,int),puts(const char *);
extern long long lseek(int,long long,int);
extern int posix_spawn(int *,const char *,const actions_t *,const spawnattr_t *,char *const[],char *const[]);
extern int posix_spawnattr_init(spawnattr_t *),posix_spawnattr_setflags(spawnattr_t *,short),posix_spawnattr_destroy(spawnattr_t *);
extern int posix_spawn_file_actions_init(actions_t *),posix_spawn_file_actions_addinherit_np(actions_t *,int);
extern int posix_spawn_file_actions_adddup2(actions_t *,int,int),posix_spawn_file_actions_destroy(actions_t *);
extern char ***_NSGetEnviron(void);

static int child(const char *path, const char *mode) {
    int pid, status;
    spawnattr_t attr=(void *)0;
    actions_t actions=(void *)0;
    char *args[]={(char *)path,(char *)mode,(void *)0};
    if (posix_spawnattr_init(&attr)) return 3;
    if (mode[0] == 's' && posix_spawnattr_setflags(&attr,0x4000)) return 4;
    if (posix_spawn_file_actions_init(&actions)) return 5;
    for (int fd=0;fd<3;fd++) if (posix_spawn_file_actions_addinherit_np(&actions,fd)) return 6;
    if (posix_spawn_file_actions_adddup2(&actions,19,42)) return 7;
    int spawned=posix_spawn(&pid,path,&actions,&attr,args,*_NSGetEnviron());
    posix_spawn_file_actions_destroy(&actions);
    posix_spawnattr_destroy(&attr);
    if (spawned) return 8;
    if (waitpid(pid,&status,0)!=pid) return 9;
    if (status) return status >> 8 ? status >> 8 : 10;
    return 0;
}

int main(int argc,char **argv) {
    if (argc != 4) return 1;
    int a=open(argv[2],0), b=open(argv[3],0);
    if (a<0 || b<0 || dup2(a,19)!=19 || dup2(b,28)!=28) return 2;
    if (a!=19) close(a);
    if (b!=28) close(b);
    int status=child(argv[1],"selected");
    if (status) return status;
    if (lseek(19,0,0)!=0) return 14;
    status=child(argv[1],"ambient");
    if (status) return status;
    puts("spawn inheritance lifecycle passed");
    return 0;
}

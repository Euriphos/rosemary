extern long read(int,void *,unsigned long);
extern int fcntl(int,int,...),puts(const char *);
int main(int argc,char **argv) {
    char value=0;
    if (argc!=2 || read(42,&value,1)!=1 || value!='A') return 11;
    int source=fcntl(19,1), ordinary=fcntl(28,1);
    if (argv[1][0]=='s') {
        if (source!=-1 || ordinary!=-1) return 12;
        puts("only file-action targets survived");
    } else {
        if (source<0 || ordinary<0) return 13;
        puts("ordinary spawn inherited existing descriptors");
    }
    return 0;
}

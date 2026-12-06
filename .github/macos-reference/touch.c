#include <mach/mach.h>
#include <sys/event.h>
#include <sys/time.h>
#include <errno.h>
#include <stdio.h>
#include <unistd.h>

static int event(int fd,mach_port_t set,unsigned flags,unsigned fflags,int data,uint64_t *buf,size_t len,int modify,int result) {
    struct kevent64_s in={0},out={0};
    EV_SET64(&in,set,EVFILT_MACHPORT,flags,fflags,0,data,(uint64_t)(uintptr_t)buf,len);
    struct timespec zero={0};
    int n=kevent64(fd,modify?&in:NULL,modify,result?&out:NULL,result,0,&zero);
    printf(" %d",n);
    if (n<0) printf("[errno=%d]",errno);
    if (n==1) printf("[f=%04x,ff=%x,u=%llu,d=%lld,x0=%s,x1=%llu]",(unsigned)out.flags,out.fflags,
       (unsigned long long)out.udata,(long long)out.data,out.ext[0]==0?"zero":out.ext[0]==(uintptr_t)buf?"buf":"other",(unsigned long long)out.ext[1]);
    return n;
}
int main(void) {
    int cases=7;
    for(int i=0;i<cases;i++) {
        mach_port_t task=mach_task_self(),set=0,member=0;
        if(mach_port_allocate(task,MACH_PORT_RIGHT_PORT_SET,&set)||mach_port_allocate(task,MACH_PORT_RIGHT_RECEIVE,&member)||mach_port_insert_member(task,member,set)) return 1;
        int kq=kqueue(); uint64_t buf[128]={0};
        unsigned initial=(i==3||i==4||i==5)?(EV_ADD|EV_DISPATCH2):EV_ADD;
        if (i==3||i==4) initial|=EV_VANISHED|EV_DISABLE;
        unsigned receive=(i==0||i==1||i==2||i==6)?MACH_RCV_MSG:0;
        printf("case=%d",i);
        if (event(kq,set,initial,receive,71,buf,sizeof(buf),1,0)<0) { puts("");close(kq);continue; }
        if(i==0||i==1||i==2) {
            unsigned touchff=i==2?MACH_RCV_MSG:0;
            event(kq,set,EV_DISABLE,touchff,72,buf,64,1,0);
            event(kq,set,EV_ENABLE,touchff,73,buf,i==1?0:128,1,0);
        }
        if (i==5) event(kq,set,EV_ADD|EV_DISPATCH2|EV_VANISHED,0,71,buf,sizeof(buf),1,0);
        mach_port_destroy(task,set);
        if(i==3||i==4) event(kq,set,EV_ENABLE|EV_UDATA_SPECIFIC,0,i==3?71:72,buf,32,1,0);
        event(kq,set,0,0,0,buf,0,0,1);
        puts("");
        mach_port_destroy(task,member);
        close(kq);
    }
    return 0;
}

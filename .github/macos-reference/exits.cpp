#include <cstdlib>
#include <cstring>
#include <unistd.h>

static void say(const char *text) { (void)write(1,text,strlen(text)); }
struct PerThread { ~PerThread() { say("tls\n"); } };
static thread_local PerThread token;
static bool recursive;
static void late() { say("late\n"); }
static void first() {
    say("handler\n");
    std::atexit(late);
    if(recursive)std::exit(14);
}
int main(int argc,char **argv) {
    if(argc!=2)return 64;
    (void)&token;
    std::atexit(first);
    say("started\n");
    if(!strcmp(argv[1],"return")) return 0;
    if(!strcmp(argv[1],"explicit")) std::exit(7);
    if(!strcmp(argv[1],"recursive")) {recursive=true;std::exit(8);}
    if(!strcmp(argv[1],"immediate")) _exit(10);
    if(!strcmp(argv[1],"immediate-c11")) _Exit(11);
    return 64;
}

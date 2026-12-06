#include <asl.h>
#include <stdio.h>
#include <string.h>

static const char *v(const char *p) {return p?p:"(nil)";}
int main(void){
    asl_object_t client=asl_open("RosemaryAPIProbe","com.apple.console",ASL_OPT_STDERR | ASL_OPT_NO_REMOTE);
    asl_object_t msg=asl_new(ASL_TYPE_MSG), query=asl_new(ASL_TYPE_QUERY), list=asl_new(ASL_TYPE_LIST);
    printf("client=%d msg=%d query=%d list=%d unknown=%d\n",!!client,!!msg,!!query,!!list,!!asl_new(7));
    if(!client||!msg||!query) return 3;
    char field[]="ABC";
    int set=asl_set(msg,"ProbeInput",field);
    field[0]='Z';
    printf("set=%d original=%s\n",set,v(asl_get(msg,"ProbeInput")));
    int overwrite=asl_set(msg,"ProbeInput","XYZ"), normalized=asl_set(msg,ASL_KEY_LEVEL,"INFO");
    printf("overwrite=%d value=%s normalized=%d level=%s missing=%s\n",overwrite,v(asl_get(msg,"ProbeInput")),normalized,v(asl_get(msg,ASL_KEY_LEVEL)),v(asl_get(msg,"NoSuchProbeKey")));
    printf("message=%d\n",asl_set(msg,ASL_KEY_MSG,"diagnostic probe"));
    printf("send=%d\n",asl_send(client,msg));
    asl_free(list);asl_free(query);asl_free(msg);asl_close(client);asl_free(NULL);asl_close(NULL);
    return 0;
}

#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int fired;
static int mode(const char *wanted) {
    const char *actual=getenv("EMUWIZ_OPTION_A_PAUSE");
    return actual && strcmp(actual,wanted)==0;
}
static void milestone(void) {
    if(fired++) return;
    const char *out=getenv("EMUWIZ_OPTION_A_READY_FD");
    const char *in=getenv("EMUWIZ_OPTION_A_GO_FD");
    if(!out || !in) _exit(90);
    if(write(atoi(out),"P",1)!=1) _exit(91);
    char c;
    if(read(atoi(in),&c,1)!=1) _exit(92);
}
int renameat(int a,const char *b,int c,const char *d) {
    static int (*next)(int,const char*,int,const char*);
    if(!next) next=dlsym(RTLD_NEXT,"renameat");
    int journal=strlen(d)>5 && strcmp(d+strlen(d)-5,".json")==0;
    if(journal && mode("journal-before")) milestone();
    int rc=next(a,b,c,d);int saved=errno;
    if(rc==0 && journal && mode("journal-after")) milestone();
    errno=saved;return rc;
}
int renameat2(int a,const char *b,int c,const char *d,unsigned int flags) {
    static int (*next)(int,const char*,int,const char*,unsigned int);
    if(!next) next=dlsym(RTLD_NEXT,"renameat2");
    if(mode("undo-before") && strcmp(b,"d.bin")==0 && strcmp(d,"s.bin")==0) milestone();
    int rc=next(a,b,c,d,flags);int saved=errno;
    if(rc==0 && mode("move-after") && strcmp(b,"s.bin")==0 && strcmp(d,"d.bin")==0) milestone();
    errno=saved;return rc;
}
int fsync(int fd) {
    static int (*next)(int);
    if(!next) next=dlsym(RTLD_NEXT,"fsync");
    struct stat s;
    if(mode("directory-eio") && fstat(fd,&s)==0 && S_ISDIR(s.st_mode)) {
        const char *out=getenv("EMUWIZ_OPTION_A_FAULT_FD");
        if(out && write(atoi(out),"F",1)!=1) _exit(93);
        errno=EIO;return -1;
    }
    return next(fd);
}

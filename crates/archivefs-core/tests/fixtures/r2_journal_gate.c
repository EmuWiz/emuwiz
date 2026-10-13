#define _GNU_SOURCE
#include <dlfcn.h>
#include <unistd.h>
#include <fcntl.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>
#include <stdatomic.h>
#include <errno.h>
static _Atomic int calls;
int renameat(int olddirfd,const char *oldpath,int newdirfd,const char *newpath) {
    static int (*real_renameat)(int,const char*,int,const char*);
    if (!real_renameat) real_renameat=dlsym(RTLD_NEXT,"renameat");
    const char *dir=getenv("ORG_REVIEW_GATE_DIR"), *leaf=getenv("ORG_REVIEW_GATE_LEAF"), *ready=getenv("ORG_REVIEW_GATE_READY"), *release=getenv("ORG_REVIEW_GATE_RELEASE");
    if (dir && leaf && ready && release && strcmp(newpath,leaf)==0) {
        char proc[64], actual[4096]; snprintf(proc,sizeof(proc),"/proc/self/fd/%d",newdirfd);
        ssize_t n=readlink(proc,actual,sizeof(actual)-1);if(n>=0)actual[n]=0;
        if(n>=0 && strcmp(actual,dir)==0) {
            int count=atomic_fetch_add(&calls,1)+1;
            const char *nth=getenv("ORG_REVIEW_GATE_NTH");int wanted=nth?atoi(nth):1;
            if(count==wanted) {
                int fd=open(ready,O_CREAT|O_EXCL|O_WRONLY|O_CLOEXEC,0600);if(fd<0)return -1;
                dprintf(fd,"renameat publication gate pid=%d count=%d destination=%s/%s\n",getpid(),count,dir,leaf);close(fd);
                int i;for(i=0;i<20000 && access(release,F_OK)!=0;i++)usleep(1000);
                if(i==20000){errno=ETIMEDOUT;return -1;}
            }
        }
    }
    return real_renameat(olddirfd,oldpath,newdirfd,newpath);
}

/* R2 publisher uses renameat2(NOREPLACE) and pinned /proc/self/fd paths.
 * Preserve the original gate and add the equivalent syscall boundary. */
int renameat2(int olddirfd,const char *oldpath,int newdirfd,const char *newpath,unsigned flags) {
    static int (*real_renameat2)(int,const char*,int,const char*,unsigned);
    if (!real_renameat2) real_renameat2=dlsym(RTLD_NEXT,"renameat2");
    const char *dir=getenv("ORG_REVIEW_GATE_DIR"), *leaf=getenv("ORG_REVIEW_GATE_LEAF"), *ready=getenv("ORG_REVIEW_GATE_READY"), *release=getenv("ORG_REVIEW_GATE_RELEASE");
    char parent[4096],actual[4096];
    const char *base=strrchr(newpath,'/');
    if(dir && leaf && ready && release && base && strcmp(base+1,leaf)==0) {
        size_t len=(size_t)(base-newpath);
        if(len < sizeof(parent)) {
            memcpy(parent,newpath,len);parent[len]=0;
            if(realpath(parent,actual) && strcmp(actual,dir)==0) {
                int count=atomic_fetch_add(&calls,1)+1;
                const char *nth=getenv("ORG_REVIEW_GATE_NTH");int wanted=nth?atoi(nth):1;
                if(count==wanted) {
                    int fd=open(ready,O_CREAT|O_EXCL|O_WRONLY|O_CLOEXEC,0600);if(fd<0)return -1;
                    dprintf(fd,"renameat2 publication gate pid=%d count=%d flags=%u\n",getpid(),count,flags);close(fd);
                    int i;for(i=0;i<20000 && access(release,F_OK)!=0;i++)usleep(1000);
                    if(i==20000){errno=ETIMEDOUT;return -1;}
                }
            }
        }
    }
    return real_renameat2(olddirfd,oldpath,newdirfd,newpath,flags);
}

#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <errno.h>
static int once;
static void wait_release(){for(int i=0;i<15000;i++){if(access(getenv("R2_DEATH_RELEASE"),F_OK)==0)return;usleep(1000);}}
int renameat2(int a,const char*x,int b,const char*y,unsigned flags){
 static int(*real)(int,const char*,int,const char*,unsigned);if(!real)real=dlsym(RTLD_NEXT,"renameat2");
 const char *root=getenv("R2_DEATH_ROOT");if(!once && root && !strncmp(y,root,strlen(root)) && strstr(y,"item0 canonical.hdf")){
  once=1;pid_t child=fork();if(child<0){errno=EIO;return -1;}
  if(child==0){wait_release();_exit(0);}
  int fd=open(getenv("R2_DEATH_READY"),O_WRONLY|O_CREAT|O_EXCL,0600);if(fd>=0){dprintf(fd,"%d\n",child);close(fd);}wait_release();
 }
 return real(a,x,b,y,flags);
}

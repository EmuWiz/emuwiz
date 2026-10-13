#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <errno.h>
static int once;
int renameat2(int a,const char*x,int b,const char*y,unsigned flags){
 static int(*real)(int,const char*,int,const char*,unsigned);if(!real)real=dlsym(RTLD_NEXT,"renameat2");
 const char *root=getenv("R2_FORK_ROOT");if(!once && root && !strncmp(y,root,strlen(root)) && strstr(y,"item0 canonical.hdf")){
  once=1;pid_t child=fork();if(child<0){errno=EIO;return -1;}
  if(child==0){dprintf(2,"FORK_CHILD %d starts a fresh public Undo request\n",getpid());void(*action)(void)=dlsym(RTLD_DEFAULT,"r2_fork_child_action");action();_exit(0);}
  int status;waitpid(child,&status,0);dprintf(2,"FORK_PARENT %d child_status=%d\n",getpid(),status);
  int fd=open(getenv("R2_FORK_READY"),O_WRONLY|O_CREAT|O_EXCL,0600);if(fd>=0){dprintf(fd,"child=%d status=%d\n",child,status);close(fd);}
  for(int i=0;i<15000;i++){if(access(getenv("R2_FORK_RELEASE"),F_OK)==0){dprintf(2,"FORK_PARENT resumes original pending ROM rename\n");return real(a,x,b,y,flags);}usleep(1000);}
  errno=ETIMEDOUT;return -1;
 }
 return real(a,x,b,y,flags);
}

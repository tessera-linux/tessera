// sparse-queue: what limits vkQueueBindSparse on RADV, and can it run beside drawing?
// Modes (argv[1]):
//   info                                         print queue families
//   cost fam qi resid usage N pattern nmem pre   time N page binds (3 runs): call, call+fence, user/sys us
//   chunks fam qi resid usage N chunk gap_us   N binds in chunks with sleeps between, nothing else running
//   holes resid usage GiB                        bind GiB x 1 GiB of address range onto one 1 GiB memory object
//   copy N                                       fallback: N scattered pages copied out of a plain buffer, one region per page
//   conc bindfam bindqi resid usage N [chunk gap_us]            fill-workload rate on fam0/q0 alone and with bind bursts on (bindfam,bindqi)
// user/sys are RUSAGE_SELF (all threads of the process), taken around the vkQueueBindSparse call only.
// usage: 0 = TRANSFER|VERTEX|INDEX|INDIRECT, 1 = those + UNIFORM|STORAGE (what tessera-pool uses)
// pattern: seq (adjacent pages, one memory), scat (holes between pages, shuffled pool pages), runs8, zero (all to pool page 0)
#define _GNU_SOURCE
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <pthread.h>
#include <sys/resource.h>
#include <stdatomic.h>
#define PG 65536ull
#define POOLPAGES 16384u
static VkInstance inst; static VkPhysicalDevice phys; static VkDevice dev;
static VkQueue q[8]; static uint32_t qfam[8]; static int nq;
static VkPhysicalDeviceMemoryProperties mp;
static uint32_t nfam; static VkQueueFamilyProperties fp[16];
static double now(void){struct timespec t;clock_gettime(CLOCK_MONOTONIC,&t);return t.tv_sec*1e6+t.tv_nsec/1e3;}
static double tcpu(int k){struct rusage r;getrusage(RUSAGE_SELF,&r);return k==0?r.ru_utime.tv_sec*1e6+r.ru_utime.tv_usec:k==1?r.ru_stime.tv_sec*1e6+r.ru_stime.tv_usec:(double)r.ru_nvcsw;}
#define CK(x) do{VkResult r_=(x);if(r_){fprintf(stderr,"%s -> %d line %d\n",#x,r_,__LINE__);exit(1);}}while(0)
static void init(void){
  VkApplicationInfo ai={.sType=VK_STRUCTURE_TYPE_APPLICATION_INFO,.apiVersion=VK_API_VERSION_1_3};
  VkInstanceCreateInfo ic={.sType=VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,.pApplicationInfo=&ai};
  CK(vkCreateInstance(&ic,0,&inst));
  uint32_t n=8; VkPhysicalDevice pd[8]; vkEnumeratePhysicalDevices(inst,&n,pd);
  phys=pd[0];
  for(uint32_t i=0;i<n;i++){VkPhysicalDeviceProperties p;vkGetPhysicalDeviceProperties(pd[i],&p);if(p.deviceType==VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU){phys=pd[i];break;}}
  vkGetPhysicalDeviceQueueFamilyProperties(phys,&nfam,0); vkGetPhysicalDeviceQueueFamilyProperties(phys,&nfam,fp);
  vkGetPhysicalDeviceMemoryProperties(phys,&mp);
  VkDeviceQueueCreateInfo qc[16]; float pr[8]={1,1,1,1,1,1,1,1}; int nqc=0;
  for(uint32_t f=0;f<nfam;f++){
    if(!(fp[f].queueFlags&VK_QUEUE_SPARSE_BINDING_BIT))continue;
    qc[nqc]=(VkDeviceQueueCreateInfo){.sType=VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,.queueFamilyIndex=f,.queueCount=fp[f].queueCount>4?4:fp[f].queueCount,.pQueuePriorities=pr};nqc++;
  }
  VkPhysicalDeviceFeatures ft={.sparseBinding=1,.sparseResidencyBuffer=1,.sparseResidencyAliased=1};
  const char*ex[]={"VK_KHR_external_memory_fd","VK_EXT_external_memory_dma_buf"};
  VkDeviceCreateInfo dc={.sType=VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,.queueCreateInfoCount=nqc,.pQueueCreateInfos=qc,.pEnabledFeatures=&ft,.enabledExtensionCount=2,.ppEnabledExtensionNames=ex};
  CK(vkCreateDevice(phys,&dc,0,&dev));
  for(int i=0;i<nqc;i++)for(uint32_t k=0;k<qc[i].queueCount;k++){vkGetDeviceQueue(dev,qc[i].queueFamilyIndex,k,&q[nq]);qfam[nq]=qc[i].queueFamilyIndex;nq++;}
}
static VkQueue getq(uint32_t fam,uint32_t qi){int c=0;for(int i=0;i<nq;i++)if(qfam[i]==fam){if(c==(int)qi)return q[i];c++;}fprintf(stderr,"no queue %u/%u\n",fam,qi);exit(1);}
static uint32_t memtype(uint32_t bits,VkMemoryPropertyFlags want,VkMemoryPropertyFlags not){for(uint32_t i=0;i<mp.memoryTypeCount;i++){VkMemoryPropertyFlags f=mp.memoryTypes[i].propertyFlags;if((bits>>i&1)&&(f&want)==want&&!(f&not))return i;}fprintf(stderr,"no memtype\n");exit(1);}
static VkBuffer mkbuf(VkDeviceSize size,VkBufferCreateFlags fl,VkBufferUsageFlags us){
  VkBufferCreateInfo bi={.sType=VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,.flags=fl,.size=size,.usage=us,.sharingMode=VK_SHARING_MODE_EXCLUSIVE};
  VkBuffer b; CK(vkCreateBuffer(dev,&bi,0,&b)); return b;}
static uint32_t usage_bits(int u){VkBufferUsageFlags f=VK_BUFFER_USAGE_TRANSFER_SRC_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT|VK_BUFFER_USAGE_VERTEX_BUFFER_BIT|VK_BUFFER_USAGE_INDEX_BUFFER_BIT|VK_BUFFER_USAGE_INDIRECT_BUFFER_BIT;if(u)f|=VK_BUFFER_USAGE_UNIFORM_BUFFER_BIT|VK_BUFFER_USAGE_STORAGE_BUFFER_BIT;return f;}
static VkDeviceMemory pool[64]; static int npool;
static void mkpool(int nmem){ // 1 GiB total, class-S-like, exported
  VkBuffer probe=mkbuf(1ull<<30,VK_BUFFER_CREATE_SPARSE_BINDING_BIT,usage_bits(1));
  VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,probe,&r);
  uint32_t t=memtype(r.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_CACHED_BIT,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT);
  vkDestroyBuffer(dev,probe,0);
  for(int i=0;i<nmem;i++){
    VkExportMemoryAllocateInfo ex={.sType=VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,.handleTypes=VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT};
    VkMemoryAllocateInfo mi={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.pNext=&ex,.allocationSize=(1ull<<30)/nmem,.memoryTypeIndex=t};
    CK(vkAllocateMemory(dev,&mi,0,&pool[i]));
  }
  npool=nmem;
}
static unsigned perm[POOLPAGES];
static void mkperm(void){for(unsigned i=0;i<POOLPAGES;i++)perm[i]=i;unsigned long s=42;for(unsigned i=POOLPAGES-1;i>0;i--){s=s*6364136223846793005ul+1442695040888963407ul;unsigned j=(s>>33)%(i+1);unsigned t=perm[i];perm[i]=perm[j];perm[j]=t;}}
// fills binds[0..N) for the pattern; resource pages start at res0
static void mkbinds(VkSparseMemoryBind*b,unsigned N,const char*pat,unsigned res0,int nmem,int unbind){
  unsigned per=POOLPAGES/nmem;
  for(unsigned i=0;i<N;i++){
    unsigned rp,pp;
    if(!strcmp(pat,"seq")){rp=res0+i;pp=i%POOLPAGES;}
    else if(!strcmp(pat,"scat")){rp=res0+2*i;pp=perm[i%POOLPAGES];}
    else if(!strcmp(pat,"zero")){rp=res0+i;pp=0;}
    else {rp=res0+(i/8)*16+i%8;pp=((i/8)*8*7+i%8)%POOLPAGES;} // runs8: 8 adjacent pages, then a gap
    b[i]=(VkSparseMemoryBind){.resourceOffset=rp*PG,.size=PG,.memory=unbind?VK_NULL_HANDLE:pool[pp/per],.memoryOffset=unbind?0:(pp%per)*PG};
  }
}
static VkFence fence; double g_cs;
static void bind_wait(VkQueue Q,VkBuffer buf,VkSparseMemoryBind*b,unsigned n,double*tcall,double*tdone,double*us,double*ss){ extern double g_cs;
  VkSparseBufferMemoryBindInfo bi={.buffer=buf,.bindCount=n,.pBinds=b};
  VkBindSparseInfo si={.sType=VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,.bufferBindCount=1,.pBufferBinds=&bi};
  double u0=tcpu(0),s0=tcpu(1),c0=tcpu(2),t0=now();
  CK(vkQueueBindSparse(Q,1,&si,fence));
  double t1=now(); double u1=tcpu(0),s1=tcpu(1); g_cs=tcpu(2)-c0;
  CK(vkWaitForFences(dev,1,&fence,1,UINT64_MAX)); double t2=now();
  CK(vkResetFences(dev,1,&fence));
  if(tcall)*tcall=t1-t0; if(tdone)*tdone=t2-t0; if(us)*us=u1-u0; if(ss)*ss=s1-s0;
}
static void mkfence(void){VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};CK(vkCreateFence(dev,&fi,0,&fence));}
static void cmd_cost(int argc,char**argv){
  unsigned fam=atoi(argv[2]),qi=atoi(argv[3]);int resid=atoi(argv[4]),usage=atoi(argv[5]);unsigned N=atoi(argv[6]);const char*pat=argv[7];int nmem=atoi(argv[8]);unsigned pre=atoi(argv[9]);
  VkQueue Q=getq(fam,qi); mkpool(nmem); mkperm(); mkfence();
  VkSparseMemoryBind*b=malloc(sizeof(*b)*(N>pre?N:pre));
  for(int run=0;run<3;run++){
    VkBuffer buf=mkbuf(16ull<<30,VK_BUFFER_CREATE_SPARSE_BINDING_BIT|(resid?VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0)|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT,usage_bits(usage));
    VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,buf,&r);
    if(pre){mkbinds(b,pre,"scat",100000,nmem,0);bind_wait(Q,buf,b,pre,0,0,0,0);}
    mkbinds(b,N,pat,0,nmem,0);
    double tc,td,us,ss; bind_wait(Q,buf,b,N,&tc,&td,&us,&ss);
    printf("bind  fam%u q%u resid%d usage%d N=%u %s nmem=%d pre=%u run%d: call %.0f us (%.2f/page) call+fence %.0f us  user %.0f sys %.0f voluntary-sleeps %.0f\n",fam,qi,resid,usage,N,pat,nmem,pre,run,tc,tc/N,td,us,ss,g_cs);
    // rebind same ranges to other pool pages (title remaps)
    mkbinds(b,N,pat,0,nmem,0); for(unsigned i=0;i<N;i++){b[i].memoryOffset=(b[i].memoryOffset+PG)%((1ull<<30)/nmem);}
    bind_wait(Q,buf,b,N,&tc,&td,&us,&ss);
    printf("rebnd fam%u q%u resid%d usage%d N=%u %s nmem=%d pre=%u run%d: call %.0f us (%.2f/page) call+fence %.0f us  user %.0f sys %.0f voluntary-sleeps %.0f\n",fam,qi,resid,usage,N,pat,nmem,pre,run,tc,tc/N,td,us,ss,g_cs);
    mkbinds(b,N,pat,0,nmem,1);
    bind_wait(Q,buf,b,N,&tc,&td,&us,&ss);
    printf("unbnd fam%u q%u resid%d usage%d N=%u %s nmem=%d pre=%u run%d: call %.0f us (%.2f/page) call+fence %.0f us  user %.0f sys %.0f voluntary-sleeps %.0f\n",fam,qi,resid,usage,N,pat,nmem,pre,run,tc,tc/N,td,us,ss,g_cs);
    vkDestroyBuffer(dev,buf,0);
  }
}
// ---- one big merged bind: one VkSparseMemoryBind of `pages` pages
static void cmd_big(int argc,char**argv){
  unsigned fam=atoi(argv[2]),qi=atoi(argv[3]);int resid=atoi(argv[4]),usage=atoi(argv[5]);unsigned pages=atoi(argv[6]);
  VkQueue Q=getq(fam,qi); mkpool(1); mkfence();
  for(int run=0;run<3;run++){
    VkBuffer buf=mkbuf(16ull<<30,VK_BUFFER_CREATE_SPARSE_BINDING_BIT|(resid?VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0)|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT,usage_bits(usage));
    VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,buf,&r);
    VkSparseMemoryBind b={.resourceOffset=0,.size=pages*PG,.memory=pool[0],.memoryOffset=0};
    double tc,td,us,ss; bind_wait(Q,buf,&b,1,&tc,&td,&us,&ss);
    printf("one bind of %u pages fam%u q%u resid%d usage%d run%d: call %.0f us (%.2f/page) call+fence %.0f user %.0f sys %.0f voluntary-sleeps %.0f\n",pages,fam,qi,resid,usage,run,tc,tc/pages,td,us,ss,g_cs);
    vkDestroyBuffer(dev,buf,0);
  }
}
// ---- chunked: N binds in chunks of C with a sleep of G us between chunks; no other work
static void cmd_chunks(int argc,char**argv){
  unsigned fam=atoi(argv[2]),qi=atoi(argv[3]);int resid=atoi(argv[4]),usage=atoi(argv[5]);unsigned N=atoi(argv[6]),C=atoi(argv[7]),G=atoi(argv[8]);
  VkQueue Q=getq(fam,qi); mkpool(1); mkperm(); mkfence();
  VkSparseMemoryBind*b=malloc(sizeof(*b)*N); mkbinds(b,N,"scat",0,1,0);
  for(int run=0;run<3;run++){
    VkBuffer buf=mkbuf(16ull<<30,VK_BUFFER_CREATE_SPARSE_BINDING_BIT|(resid?VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0)|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT,usage_bits(usage));
    VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,buf,&r);
    double t0=now(),inb=0;
    for(unsigned o=0;o<N;o+=C){unsigned n=N-o<C?N-o:C;double tc,td;bind_wait(Q,buf,b+o,n,&tc,&td,0,0);inb+=td;if(G){struct timespec ts={0,G*1000L};nanosleep(&ts,0);}}
    double tot=now()-t0;
    printf("chunks fam%u q%u resid%d usage%d N=%u chunk %u gap %u us run%d: total %.1f ms, of which in bind+fence %.1f ms (%.1f us/bind)\n",fam,qi,resid,usage,N,C,G,run,tot/1e3,inb/1e3,inb/N);
    vkDestroyBuffer(dev,buf,0);
  }
}
// ---- holes: bind `gib` GiB of resource range to one 1 GiB memory object, 1 GiB per bind (aliased)
static void cmd_holes(int argc,char**argv){
  int resid=atoi(argv[2]),usage=atoi(argv[3]);unsigned gib=atoi(argv[4]);
  VkQueue Q=getq(0,0); mkpool(1); mkfence();
  VkSparseMemoryBind*b=malloc(sizeof(*b)*gib);
  for(int run=0;run<3;run++){
    VkBuffer buf=mkbuf(16ull<<40,VK_BUFFER_CREATE_SPARSE_BINDING_BIT|(resid?VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0)|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT,usage_bits(usage));
    VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,buf,&r);
    for(unsigned i=0;i<gib;i++)b[i]=(VkSparseMemoryBind){.resourceOffset=(uint64_t)i<<30,.size=1ull<<30,.memory=pool[0],.memoryOffset=0};
    double tc,td,us,ss; bind_wait(Q,buf,b,gib,&tc,&td,&us,&ss);
    printf("holes resid%d usage%d %u x 1 GiB onto one 1 GiB memory object run%d: %.1f ms (%.2f ms per GiB) user %.0f sys %.0f us\n",resid,usage,gib,run,td/1e3,td/1e3/gib,us,ss);
    // then a 64 KiB title page replaced inside a hole
    VkSparseMemoryBind one={.resourceOffset=(1ull<<30)/2,.size=PG,.memory=pool[0],.memoryOffset=PG*5};
    bind_wait(Q,buf,&one,1,&tc,&td,0,0);
    printf("   one 64 KiB rebind inside a hole: %.0f us\n",td);
    vkDestroyBuffer(dev,buf,0);
  }
}
// ---- copy: fallback of section 5.3. N scattered 64 KiB pages of a plain 1 GiB buffer copied to a device-local scratch, one region per page
static void cmd_copy(int argc,char**argv){
  unsigned N=atoi(argv[2]); mkperm(); mkfence();
  VkQueue Q=getq(0,0);
  VkBuffer src=mkbuf(1ull<<30,0,VK_BUFFER_USAGE_TRANSFER_SRC_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT);
  VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,src,&r);
  VkMemoryAllocateInfo mi={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=r.size,.memoryTypeIndex=memtype(r.memoryTypeBits,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT|VK_MEMORY_PROPERTY_HOST_CACHED_BIT,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)};
  VkDeviceMemory sm; CK(vkAllocateMemory(dev,&mi,0,&sm)); CK(vkBindBufferMemory(dev,src,sm,0));
  void*p; CK(vkMapMemory(dev,sm,0,VK_WHOLE_SIZE,0,&p)); memset(p,1,1ull<<30); // touch so pages exist
  VkBuffer dst=mkbuf(N*PG,0,VK_BUFFER_USAGE_TRANSFER_DST_BIT); VkMemoryRequirements dr; vkGetBufferMemoryRequirements(dev,dst,&dr);
  VkMemoryAllocateInfo dm={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=dr.size,.memoryTypeIndex=memtype(dr.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT)};
  VkDeviceMemory dmem; CK(vkAllocateMemory(dev,&dm,0,&dmem)); CK(vkBindBufferMemory(dev,dst,dmem,0));
  VkCommandPoolCreateInfo pi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=0,.flags=VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT}; VkCommandPool cp; CK(vkCreateCommandPool(dev,&pi,0,&cp));
  VkCommandBufferAllocateInfo ci={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=cp,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1}; VkCommandBuffer cb; CK(vkAllocateCommandBuffers(dev,&ci,&cb));
  VkBufferCopy*rg=malloc(sizeof(*rg)*N);
  for(int mode=0;mode<2;mode++)for(int run=0;run<3;run++){
    unsigned nr=mode?1:N; // mode 1: one contiguous region of N pages (what a run costs)
    for(unsigned i=0;i<N;i++)rg[i]=(VkBufferCopy){.srcOffset=(uint64_t)perm[i]*PG,.dstOffset=(uint64_t)i*PG,.size=PG};
    if(mode)rg[0]=(VkBufferCopy){.srcOffset=0,.dstOffset=0,.size=(uint64_t)N*PG};
    double rec0=now();
    VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,.flags=VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT};
    CK(vkResetCommandBuffer(cb,0)); CK(vkBeginCommandBuffer(cb,&bi)); vkCmdCopyBuffer(cb,src,dst,nr,rg); CK(vkEndCommandBuffer(cb));
    VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cb};
    double t0=now(); CK(vkQueueSubmit(Q,1,&si,fence)); CK(vkWaitForFences(dev,1,&fence,1,UINT64_MAX)); double t1=now(); CK(vkResetFences(dev,1,&fence));
    printf("copy %s %u pages (%u MiB) run%d: record %.0f us, submit+wait %.0f us (%.2f GB/s)\n",mode?"one contiguous region":"one region per scattered page",N,N/16,run,t0-rec0,t1-t0,(double)N*PG/(t1-t0)/1e3);
  }
}
// ---- concurrency
static unsigned CH,GAP; static atomic_int stop; static VkQueue BQ; static VkBuffer sbuf; static unsigned BN; static VkSparseMemoryBind*bb; static atomic_long bursts; static double bmax,bsum;
static void*binder(void*a){VkFence f; VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO};CK(vkCreateFence(dev,&fi,0,&f));
  while(!atomic_load(&stop)){
    double t0=now();
    for(unsigned o=0;o<BN&&!atomic_load(&stop);o+=CH){
      unsigned n=BN-o<CH?BN-o:CH;
      VkSparseBufferMemoryBindInfo bi={.buffer=sbuf,.bindCount=n,.pBinds=bb+o};
      VkBindSparseInfo si={.sType=VK_STRUCTURE_TYPE_BIND_SPARSE_INFO,.bufferBindCount=1,.pBufferBinds=&bi};
      CK(vkQueueBindSparse(BQ,1,&si,f)); CK(vkWaitForFences(dev,1,&f,1,UINT64_MAX)); CK(vkResetFences(dev,1,&f));
      if(GAP){struct timespec ts={0,GAP*1000L};nanosleep(&ts,0);}
    }
    double t=now()-t0; bsum+=t; if(t>bmax)bmax=t; atomic_fetch_add(&bursts,1);
  } return 0;}
static int cmpd(const void*a,const void*b){double x=*(double*)a,y=*(double*)b;return x<y?-1:x>y;}
static void cmd_conc(int argc,char**argv){
  unsigned bfam=atoi(argv[2]),bqi=atoi(argv[3]);int resid=atoi(argv[4]),usage=atoi(argv[5]);BN=atoi(argv[6]);CH=argc>7?atoi(argv[7]):BN;GAP=argc>8?atoi(argv[8]):0;if(!CH)CH=BN;
  mkpool(1); mkperm(); BQ=getq(bfam,bqi); VkQueue AQ=getq(0,0);
  sbuf=mkbuf(16ull<<30,VK_BUFFER_CREATE_SPARSE_BINDING_BIT|(resid?VK_BUFFER_CREATE_SPARSE_RESIDENCY_BIT:0)|VK_BUFFER_CREATE_SPARSE_ALIASED_BIT,usage_bits(usage));
  VkMemoryRequirements r; vkGetBufferMemoryRequirements(dev,sbuf,&r);
  bb=malloc(sizeof(*bb)*BN); mkbinds(bb,BN,"scat",0,1,0);
  // workload on queue A: a command buffer of 5000 small copies between two plain device buffers, submit+fence
  VkBuffer wb=mkbuf(1<<20,0,VK_BUFFER_USAGE_TRANSFER_SRC_BIT|VK_BUFFER_USAGE_TRANSFER_DST_BIT); VkMemoryRequirements wr; vkGetBufferMemoryRequirements(dev,wb,&wr);
  VkMemoryAllocateInfo wm={.sType=VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,.allocationSize=wr.size,.memoryTypeIndex=memtype(wr.memoryTypeBits,VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,0)};
  VkDeviceMemory wmem; CK(vkAllocateMemory(dev,&wm,0,&wmem)); CK(vkBindBufferMemory(dev,wb,wmem,0));
  VkCommandPoolCreateInfo pi={.sType=VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,.queueFamilyIndex=0}; VkCommandPool cp; CK(vkCreateCommandPool(dev,&pi,0,&cp));
  VkCommandBufferAllocateInfo ci={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,.commandPool=cp,.level=VK_COMMAND_BUFFER_LEVEL_PRIMARY,.commandBufferCount=1}; VkCommandBuffer cb; CK(vkAllocateCommandBuffers(dev,&ci,&cb));
  VkCommandBufferBeginInfo bi={.sType=VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO}; CK(vkBeginCommandBuffer(cb,&bi));
  for(int i=0;i<5000;i++){VkBufferCopy c={.srcOffset=(i%64)*256,.dstOffset=(512<<10)+(i%64)*256,.size=256};vkCmdCopyBuffer(cb,wb,wb,1,&c);} CK(vkEndCommandBuffer(cb));
  VkFence af; VkFenceCreateInfo fi={.sType=VK_STRUCTURE_TYPE_FENCE_CREATE_INFO}; CK(vkCreateFence(dev,&fi,0,&af));
  VkSubmitInfo si={.sType=VK_STRUCTURE_TYPE_SUBMIT_INFO,.commandBufferCount=1,.pCommandBuffers=&cb};
  for(int phase=0;phase<2;phase++){ for(int run=0;run<3;run++){
    pthread_t th; atomic_store(&stop,0); atomic_store(&bursts,0); bmax=bsum=0;
    if(phase)pthread_create(&th,0,binder,0);
    double lat[200000]; int n=0; double t0=now(),lim=2e6; // 2 s
    while(now()-t0<lim&&n<200000){double a=now();CK(vkQueueSubmit(AQ,1,&si,af));CK(vkWaitForFences(dev,1,&af,1,UINT64_MAX));CK(vkResetFences(dev,1,&af));lat[n++]=now()-a;}
    double el=now()-t0; atomic_store(&stop,1); if(phase)pthread_join(th,0);
    qsort(lat,n,sizeof(double),cmpd); double s=0;for(int i=0;i<n;i++)s+=lat[i];
    printf("%s bind(fam%u q%u resid%d usage%d N=%u chunk %u gap %u us) run%d: submits/s %.0f  mean %.0f us p50 %.0f p99 %.0f max %.0f us | bursts %ld (mean %.1f ms, max %.1f ms)\n",phase?"WITH":"ALONE",bfam,bqi,resid,usage,BN,CH,GAP,run,n/(el/1e6),s/n,lat[n/2],lat[(int)(n*0.99)],lat[n-1],atomic_load(&bursts),atomic_load(&bursts)?bsum/atomic_load(&bursts)/1e3:0,bmax/1e3);
  }}
}
int main(int argc,char**argv){
  init();
  if(!strcmp(argv[1],"info")){for(uint32_t f=0;f<nfam;f++)printf("family %u: count %u flags 0x%x %s%s%s%s\n",f,fp[f].queueCount,fp[f].queueFlags,fp[f].queueFlags&1?"GFX ":"",fp[f].queueFlags&2?"COMPUTE ":"",fp[f].queueFlags&4?"TRANSFER ":"",fp[f].queueFlags&8?"SPARSE":"");}
  else if(!strcmp(argv[1],"cost"))cmd_cost(argc,argv);
  else if(!strcmp(argv[1],"big"))cmd_big(argc,argv);
  else if(!strcmp(argv[1],"holes"))cmd_holes(argc,argv);
  else if(!strcmp(argv[1],"copy"))cmd_copy(argc,argv);
  else if(!strcmp(argv[1],"chunks"))cmd_chunks(argc,argv);
  else if(!strcmp(argv[1],"conc"))cmd_conc(argc,argv);
  return 0;
}

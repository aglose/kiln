from clean_race import *
prepare()
fresh("tandoor")
env=environment("tandoor")
env["TANDOOR_JAVA_OPTIONS"]="-javaagent:/tmp/agent.jar --add-exports=java.base/jdk.internal.org.objectweb.asm=ALL-UNNAMED -Dcom.android.tools.r8.printtimes=true"
output,stats=measured(APP,env,command("tandoor",False),"profile")
print(stats)
print([(kind_of(step["step"]),step.get("seconds")) for step in json.loads(output)["steps"] if kind_of(step["step"])=="R8" or "compose mapping" in step["step"]])
phases=defaultdict(lambda: [0,0,0,0])
calls=defaultdict(lambda:[0,0,0])
for line in Path('/tmp/dex-phases').read_text().splitlines():
 if line.startswith('reads '): reads=line
 elif line.startswith('counts '):
  _,n,e,cp,workers,each=line.split()
  a=calls[(workers,each, int(n)<50,int(cp)>0)]
  a[0]+=1;a[1]+=int(n);a[2]+=int(e)
 else:
  k,w,c,p=line.rsplit(" ",3)
  a=phases[k]
  a[0]+=1;a[1]+=int(w);a[2]+=int(c);a[3]+=int(p)
print(reads,dict(calls))
for name,(count,wall,cpu,proc) in sorted(phases.items(),key=lambda x:-x[1][1]):
 if wall>120000: print(name,count,round(wall/1e6,3),round(cpu/1e6,3),round(proc/1e6,3))

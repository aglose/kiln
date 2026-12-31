from clean_race import *
from homesafe_defaults import scoped, killed

def digest(path):
    return sha256(path.read_bytes()).hexdigest()

def evidence(data):
    made = APP / data["bundle" if config()[1] == "bundle" else "apk"]
    assert made.is_file()
    files = [made]
    if config()[-1]:
        assert (made.parent / "mapping.txt").is_file()
        files.extend(f for f in made.parent.glob("*.txt") if f.is_file())
        files.extend(f for f in (made.parent / "r8").glob("*.txt") if f.is_file())
        files.extend(f for f in (APP / ".tandoor").glob("**/lint-vital/results.*") if f.is_file())
    return {str(f.relative_to(APP)): digest(f) for f in files} | {"warnings": sha256(json.dumps(data["warnings"],sort_keys=True).encode()).hexdigest()}

prepare()
fresh("tandoor")
data,_=build("tandoor",False)
reference=evidence(json.loads(data))
stop_all()
index=int(os.environ["RUNNER_INDEX"])
print("CPU",cpu_model(),"Reports and artifacts",len(reference)-1)
for pair in range(int(os.environ["PAIRS"])):
    for engine in (["tandoor","candidate"] if (index+pair)%2==0 else ["candidate","tandoor"]):
        fresh("tandoor")
        forget_derived()
        settle()
        cmd=command("tandoor",True,engine=engine)
        env=environment("tandoor")
        if index==2: cmd=scoped(cmd,env,RACE/"events")
        output, stats=measured(APP,env,cmd,"offline")
        stop_all()
        if index==2: assert not killed((RACE/"events").read_text())
        data=json.loads(output)
        current=evidence(data)
        bad=[Path(f).name for f in reference.keys()|current.keys() if current.get(f)!=reference.get(f)]
        if bad:
            print("Mismatch",len(bad),"warnings" in bad, "mapping.txt" in bad, any(f.endswith((".aab",".apk")) for f in bad))
            raise Failed("output mismatch")
        split=Counter()
        for s in data["steps"]:
            typ=s["step"].partition(" ")[2]
            split[typ if typ in ("compose mapping","profile rules","shrink","bundle","apk") else kind_of(s["step"])]+=s["seconds"]
        print("PAIR",pair,engine,stats,"threads",data["settings"]["threads"],"heap",data["settings"]["heap"],{k:round(v,3) for k,v in split.items()},"identical",flush=True)

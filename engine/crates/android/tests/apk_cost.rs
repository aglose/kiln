// Isolate the writer. Synthetic shape from 53029125754, no application data.
use tandoor_android::{apk::{self, Entry, Options, Source}, sign::Signer, zip};
use sha2::{Digest, Sha256};
use std::{fs,path::{PathBuf,Path},time::Instant};

fn make_inputs(dir: &Path) -> Vec<PathBuf> {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("native"),vec![10u8; 33<<20]).unwrap();
    fs::write(dir.join("dex"),vec![7u8; 273<<10]).unwrap();
    let mut resources: Vec<_> = (0..2971).map(|n|(format!("res/data/{n}.xml"),vec![n as u8; 6000])).collect();
    resources.push(("AndroidManifest.xml".into(),vec![0;16384]));
    (0..3).map(|index| {
        let path=dir.join(format!("ap{index}"));
        resources.truncate(2972);
        resources.push(("resources.arsc".into(),vec![index as u8;(19<<20)+if index==2 {4096} else {0}]));
        fs::write(&path,zip::stored(&resources).unwrap()).unwrap();
        path
    }).collect()
}
#[test]
fn apk_cost() {
    let dir=PathBuf::from(std::env::var_os("OUTPUT_DIR").unwrap());
    let paths=make_inputs(&dir);
    let key=Signer::load(Path::new("tests/fixtures/test.pkcs12"),"storepw","mixed","storepw").unwrap();
    let out=dir.join("out.apk");
    let state=dir.join("state");
    let opts=Options {signer:Some(&key), min_sdk:26, level:3, threads:3, state:Some(&state)};
    let file=|name:String,path:&str| Entry{name,source:Source::File(dir.join(path)),stored:true};
    let mut base=vec![file("lib/x86/libnative.so".into(),"native")];
    base.extend((0..658).map(|i|Entry{name:format!("assets/{i}"),source:Source::Bytes(vec![55;200]),stored:true}));
    base.extend((2..=397).map(|i| file(apk::dex_name(i),"dex")));
    for i in 1..=3 {
        fs::write(dir.join(format!("app-{i}")),vec![i as u8; (3<<20)+if i==3 {1024} else {0}]).unwrap();
    }
    for file in fs::read_dir(&dir).unwrap() {
        fs::OpenOptions::new().write(true).open(file.unwrap().path()).unwrap().sync_all().unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    let round=std::env::var("ROUND").unwrap();
    for (case,res,n,_delta) in [
        ("first",0,1,0),("edit",0,2,0),("undo",0,1,0),("size",0,3,1024),
        ("value",1,3,1024),("branch",0,1,0),("value-shift",2,1,0),("return",0,1,0),
        ("body",0,2,0),("redo",0,1,0),
    ] {
        let mut entries=base.clone();
        entries.extend(apk::linked_resources(&paths[res]).unwrap());
        entries.push(file("classes.dex".into(), &format!("app-{n}")));
        let start=Instant::now();
        let report=apk::write(&out,entries,&opts).unwrap();
        let elapsed=start.elapsed().as_micros();
        // Do not charge this build's pending async writes to the next build.
        for p in [&out, &state] {
            fs::OpenOptions::new().write(true).open(p).unwrap().sync_all().unwrap();
        }
        let mut sha=Sha256::new();
        use std::io::Read;
        let mut input=fs::File::open(&out).unwrap();
        let mut block=vec![0;1<<20];
        loop {
            let count=input.read(&mut block).unwrap();
            if count==0 {break}
            sha.update(&block[..count]);
        }
        let digest:String=sha.finalize().iter().map(|b|format!("{b:02x}")).collect();
        println!("cost {round} {case} {elapsed} {} {} {} {}",report.reused,report.unmoved,report.bytes,digest);
    }
    fs::remove_dir_all(&dir).unwrap();
}

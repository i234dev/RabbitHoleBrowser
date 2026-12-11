//! Forced-layout cost on a feed of custom elements with shadow roots
//! (constructable / adopted style sheets, slots, `::part`, `:host`,
//! `:host-context`, `::slotted`), a sticky header, one attribute toggled
//! per measurement, and batches of 25 posts appended to the feed.
//! `cargo run --release -p rabbithole-engine --example shadow_feed_bench`
//! Env: `RH_FEED_POSTS` (default 500, ~10 elements each), `RH_FEED_ITERS`
//! (default 60), `RH_FEED_MODE` = `adopted` (default, one shared sheet),
//! `style` (a `<style>` element per shadow root), `unique` (a distinct sheet
//! per root) or `plain` (no shadow). `RH_FEED_DOCRULES` sets the number of
//! generated document stylesheet entries (default 0, several rules each).
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};
use std::time::{Duration, Instant};

fn env_num<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn sheet_css(prefix: &str, rules: usize) -> String {
    let mut s = String::new();
    s.push_str(":host{display:block;position:relative;padding:8px;border-bottom:1px solid #ccc;color:#222}");
    s.push_str(":host([data-hot]){background:#fffbe0}:host(.pinned){border-left:3px solid #c00}");
    s.push_str(":host-context(.dark) .title{color:#eee}:host-context(body.compact) .card{padding:2px}");
    s.push_str("::slotted(a){color:#06c;text-decoration:none}::slotted(span){font-size:12px}");
    s.push_str(".card{display:flex;flex-direction:column;gap:4px}.title{margin:0;font-size:16px;line-height:1.3}");
    s.push_str(".body{font-size:14px;line-height:1.4}.actions{display:flex;gap:8px}.btn{padding:4px 8px;border:1px solid #888;border-radius:4px;background:#f4f4f4}");
    s.push_str(".btn:hover{background:#e8e8e8}.btn.up[aria-pressed=true]{color:#f60}[part=card]{box-sizing:border-box}");
    for i in 0..rules.saturating_sub(12) {
        s.push_str(&format!(".{prefix}-r{i}{{margin:{}px;padding:{}px;color:#{:06x}}}", i % 7, i % 5, (i * 2654435761usize) & 0xffffff));
        if i % 6 == 0 {
            s.push_str(&format!(".card .{prefix}-r{i}:not(.off)>span:first-child{{opacity:.{}}}", i % 9 + 1));
        }
    }
    s
}

/// A document-level sheet of `n` rules of mixed shapes (class, descendant,
/// child, `:hover`, `:not`, attribute and `@media` selectors).
fn doc_css(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(&format!(".c{i}{{margin:{}px;padding:{}px;color:#{:06x}}}", i % 9, i % 4, (i * 40503) & 0xffffff));
        if i % 3 == 0 {
            s.push_str(&format!(".w{i} .c{i}{{border:1px solid #{:06x}}}", (i * 977) & 0xffffff));
        }
        if i % 4 == 0 {
            s.push_str(&format!(".w{i}>.c{i}:not(.off){{opacity:.9}}"));
        }
        if i % 5 == 0 {
            s.push_str(&format!("a.c{i}:hover{{text-decoration:underline}}"));
        }
        if i % 7 == 0 {
            s.push_str(&format!("[data-k{i}]{{display:block}}feed-post[data-k{i}]{{color:red}}"));
        }
        if i % 11 == 0 {
            s.push_str(&format!("@media (min-width:{}px){{.c{i}{{margin:0}}}}", 300 + i % 900));
        }
    }
    s
}

fn main() {
    let docrules: usize = env_num("RH_FEED_DOCRULES", 0);
    let posts: usize = env_num("RH_FEED_POSTS", 500);
    let iters: usize = env_num("RH_FEED_ITERS", 60);
    let mode = std::env::var("RH_FEED_MODE").unwrap_or_else(|_| "adopted".into());
    let css = sheet_css("p", 50).replace('\\', "\\\\").replace('`', "\\`");
    let actions_css = sheet_css("a", 20).replace('\\', "\\\\").replace('`', "\\`");
    let attach = match mode.as_str() {
        "adopted" => "const r=this.attachShadow({mode:'open'});r.adoptedStyleSheets=[SHEET];r.innerHTML=TPL;",
        "style" => "const r=this.attachShadow({mode:'open'});r.innerHTML='<style>'+CSS+'</style>'+TPL;",
        "unique" => "const r=this.attachShadow({mode:'open'});const sh=new CSSStyleSheet();sh.replaceSync(CSS);r.adoptedStyleSheets=[sh];r.innerHTML=TPL;",
        _ => "this.innerHTML=TPL;",
    };
    let attach_actions = match mode.as_str() {
        "adopted" => "const r=this.attachShadow({mode:'open'});r.adoptedStyleSheets=[ASHEET];r.innerHTML=ATPL;",
        "style" => "const r=this.attachShadow({mode:'open'});r.innerHTML='<style>'+ACSS+'</style>'+ATPL;",
        "unique" => "const r=this.attachShadow({mode:'open'});const sh=new CSSStyleSheet();sh.replaceSync(ACSS);r.adoptedStyleSheets=[sh];r.innerHTML=ATPL;",
        _ => "this.innerHTML=ATPL;",
    };
    let docsheet = doc_css(docrules);
    let docr = docrules.max(1);
    let html = format!(
        r##"<!doctype html><html><head><meta name=viewport content="width=device-width"><style>
body{{margin:0;font:14px sans-serif}}
header{{position:sticky;top:0;height:48px;background:#fff;z-index:5;border-bottom:1px solid #999}}
header nav a{{margin-right:8px}}
#feed{{display:block}}
body.scrolled header{{box-shadow:0 1px 4px #000}}
body.dark feed-post{{color:#ddd}}
#feed[data-busy] feed-post{{opacity:.99}}
feed-post a{{color:#06c}}
header.stuck{{background:#eee}}
{docsheet}
:root{{--accent:#f60}}feed-post{{--post-gap:8px}}
</style></head><body class="dark">
<header><nav><a href=#>Home</a><a href=#>Popular</a><a href=#>All</a></nav></header>
<main id=feed></main>
<script>
const CSS=`{css}`, ACSS=`{actions_css}`;
let SHEET, ASHEET;
if ('{mode}'==='adopted') {{ SHEET=new CSSStyleSheet(); SHEET.replaceSync(CSS); ASHEET=new CSSStyleSheet(); ASHEET.replaceSync(ACSS); }}
const TPL='<div class="card p-r1 p-r2" part="card"><h3 class="title"><slot name="title"></slot></h3><div class="body"><slot></slot></div><post-actions part="actions"></post-actions></div>';
const ATPL='<div class="bar"><button class="btn up" part="btn" aria-pressed="false">Up</button><button class="btn down a-r1" part="btn">Down</button><button class="btn a-r2">Comment</button><button class="btn">Share</button></div>';
class PostActions extends HTMLElement {{ constructor() {{ super(); {attach_actions} }} }}
class Post extends HTMLElement {{ constructor() {{ super(); {attach} }} }}
customElements.define('post-actions', PostActions);
customElements.define('feed-post', Post);
let nextId=0;
function addPosts(n) {{
  const f=document.getElementById('feed');
  for (let i=0;i<n;i++) {{
    const p=document.createElement('feed-post');
    p.id='p'+nextId; p.className='c'+(nextId%{docr})+' c'+((nextId*7)%{docr})+' w'+((nextId*3)%{docr}); p.setAttribute('data-i', nextId); if (nextId%7==0) p.classList.add('pinned');
    p.innerHTML='<a slot="title" href="#">Post title number '+nextId+' with some words in it</a><span>by user'+nextId+'</span><div>Body text of post '+nextId+'. Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua.</div>';
    f.appendChild(p); nextId++;
  }}
}}
addPosts({posts});
let tog=0;
function step() {{
  const p=document.getElementById('p'+((tog*37)%nextId)); tog++;
  p.toggleAttribute('data-hot');
  return document.getElementById('feed').getBoundingClientRect().height + p.offsetHeight;
}}
function stepBody() {{ document.body.classList.toggle('scrolled'); return document.getElementById('feed').offsetHeight; }}
function stepBodyDark() {{ document.body.classList.toggle('dark'); return document.getElementById('feed').offsetHeight; }}
function stepFeed() {{ document.getElementById('feed').toggleAttribute('data-busy'); return document.getElementById('feed').offsetHeight; }}
function stepHeader() {{ document.querySelector('header').classList.toggle('stuck'); return document.getElementById('feed').offsetHeight; }}
function stepVar() {{ tog++; document.documentElement.style.setProperty('--accent', tog%2?'#06f':'#f60'); return document.getElementById('feed').offsetHeight; }}
function stepHostClass() {{ const p=document.getElementById('p'+((tog*37)%nextId)); tog++; p.classList.toggle('pinned'); return p.offsetHeight; }}
let sn=0;
function addStyle() {{ const st=document.createElement('style'); st.textContent='.dyn'+(sn++)+'{{color:red;margin:1px}}'; document.head.appendChild(st); return document.getElementById('feed').offsetHeight; }}
function addStyleMatching() {{ const st=document.createElement('style'); st.textContent='#p'+((sn++)%nextId)+'{{padding:17px}}'; document.head.appendChild(st); return document.getElementById('feed').offsetHeight; }}
function insertRule() {{ if(!window.__s){{window.__s=document.createElement('style');document.head.appendChild(window.__s);}} window.__s.sheet.insertRule('.ir'+(sn++)+'{{color:blue}}',0); return document.getElementById('feed').offsetHeight; }}
let DS=null;
function adoptDoc() {{ const sh=new CSSStyleSheet(); sh.replaceSync('.ad'+(sn++)+'{{color:green}}'); DS=(DS||[]).concat([sh]); document.adoptedStyleSheets=DS; return document.getElementById('feed').offsetHeight; }}
function replaceShared() {{ if (SHEET) {{ SHEET.insertRule('.rs'+(sn++)+'{{color:blue}}',0); }} return document.getElementById('feed').offsetHeight; }}
let kinds=0;
function newKind() {{
  const k=kinds++; const sh=new CSSStyleSheet(); sh.replaceSync(CSS.replace(/\.p-r/g,'.k'+k+'-r'));
  class K extends HTMLElement {{ constructor() {{ super(); const r=this.attachShadow({{mode:'open'}}); r.adoptedStyleSheets=[sh]; r.innerHTML=TPL; }} }}
  customElements.define('kind-'+k, K);
  const f=document.getElementById('feed');
  for (let i=0;i<25;i++) {{ const p=document.createElement('kind-'+k); p.innerHTML='<a slot=title href=#>t</a><div>body '+i+'</div>'; f.appendChild(p); }}
  return f.offsetHeight;
}}
function toggleOnly() {{ const p=document.getElementById('p'+((tog*37)%nextId)); tog++; p.toggleAttribute('data-hot'); }}
</script></body></html>"##
    );
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    e.loader.load_images = false;
    let url = Url::parse("https://feed.test/").unwrap();
    let t = Instant::now();
    let mut page = e.load_html(&html, url, Viewport { width: 412.0, height: 800.0 });
    println!("mode={mode} posts={posts}: load+first layout {:.0} ms, {} nodes", t.elapsed().as_secs_f64() * 1000.0, page.doc.nodes.len());
    for _ in 0..5 {
        e.tick(&mut page);
    }
    if let Ok(f) = std::env::var("RH_FEED_ONLY") {
        // Loop one script function (for sampling profilers).
        for _ in 0..iters {
            let _ = e.eval_in_page(&mut page, &format!("{f}()"));
        }
        return;
    }
    let stat = |name: &str, v: &mut Vec<f64>| {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let sum: f64 = v.iter().sum();
        println!("{name:<34} median {:8.3} ms  mean {:8.3}  max {:8.3}  (n={})", v[v.len() / 2], sum / v.len() as f64, v[v.len() - 1], v.len());
    };
    // eval_in_page settles after the script (restyle + layout), so the
    // time of a mutating eval includes the whole flush.
    let timed = |e: &Engine, page: &mut rabbithole_engine::Page, src: &str| {
        let t = Instant::now();
        let _ = e.eval_in_page(page, src);
        t.elapsed().as_secs_f64() * 1000.0
    };
    let mut v = vec![];
    for _ in 0..iters {
        v.push(timed(&e, &mut page, "toggleOnly()"));
    }
    stat("toggle attr (eval + settle)", &mut v);
    let mut v = vec![];
    for _ in 0..iters {
        v.push(timed(&e, &mut page, "step()"));
    }
    // 20 toggle+read round trips inside one script task: the forced layouts
    // only (no display list, one settle at the end).
    let mut loopv = vec![];
    for _ in 0..(iters / 4).max(5) {
        loopv.push(timed(&e, &mut page, "for(let i=0;i<20;i++)step();") / 20.0);
    }
    stat("forced layout only (per step, x20)", &mut loopv);
    stat("toggle + forced layout reads", &mut v);
    for f in ["newKind", "addStyle", "addStyleMatching", "insertRule", "adoptDoc", "replaceShared", "stepBody", "stepBodyDark", "stepFeed", "stepHeader", "stepVar", "stepHostClass"] {
        let mut v = vec![];
        for _ in 0..(iters / 4).max(5) {
            v.push(timed(&e, &mut page, &format!("{f}()")));
        }
        stat(&format!("{f}()"), &mut v);
    }
    let (mut fs, mut fl, mut fd) = (vec![], vec![], vec![]);
    for _ in 0..(iters / 6).max(3) {
        page.invalidate_all();
        let t0 = Instant::now();
        e.flush_style(&mut page);
        let t1 = Instant::now();
        e.flush_layout(&mut page);
        let t2 = Instant::now();
        e.rebuild_display_list(&mut page);
        let t3 = Instant::now();
        fs.push((t1 - t0).as_secs_f64() * 1000.0);
        fl.push((t2 - t1).as_secs_f64() * 1000.0);
        fd.push((t3 - t2).as_secs_f64() * 1000.0);
    }
    stat("FULL: flush_style", &mut fs);
    stat("FULL: flush_layout", &mut fl);
    stat("FULL: display list", &mut fd);
    let (mut add, mut after) = (vec![], vec![]);
    for _ in 0..(iters / 4).max(5) {
        add.push(timed(&e, &mut page, "addPosts(25)"));
        after.push(timed(&e, &mut page, "step()"));
    }
    stat("add 25 posts (eval + settle)", &mut add);
    stat("step() right after adding", &mut after);
    // Phase 4: one real frame (tick + present).
    let mut fr = vec![];
    for _ in 0..iters / 2 {
        let _ = e.eval_in_page(&mut page, "toggleOnly()");
        let t = Instant::now();
        e.tick(&mut page);
        e.present(&mut page);
        fr.push(t.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    stat("toggle + tick + present", &mut fr);
    println!("nodes now: {}", page.doc.nodes.len());
}

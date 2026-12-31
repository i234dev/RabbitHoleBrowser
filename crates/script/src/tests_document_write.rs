//! Causal document.write ordering/continuation controls, without DOM repair.
use crate::tests::{find,run,setup};
use rabbithole_dom::{Document,NodeId};

fn assert_ids(doc:&Document,parent:NodeId,expected:&[&str]) {
    let actual:Vec<_>=doc.child_elements(parent).filter_map(|node|doc.attr(node,"id").map(str::to_owned)).collect();
    assert_eq!(actual.join("|"),expected.join("|"),"{}",doc.dump());
}

#[test]
fn loading_script_writes_stay_in_call_order_before_the_original_tail() {
    let (mut env,mut host)=setup("<div id=a>antes</div><script id=s></script><div id=b>despues</div>");
    host.set_current_script(Some(find(&env,"script")));
    run(&mut env,&mut host,r#"
        for(var i=1;i<=3;i++) document.write('<p class=w id=w'+i+'>linea '+i+'</p>');
    "#);
    host.set_current_script(None);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s","w1","w2","w3","b"]);
    let text:Vec<_>=env.doc.descendants(Document::ROOT).filter(|&node|env.doc.attr(node,"class")==Some("w")).map(|node|env.doc.text_content(node)).collect();
    assert_eq!(text.join("|"),"linea 1|linea 2|linea 3");
}

#[test]
fn loading_script_inside_a_div_keeps_its_parent_and_tail() {
    let (mut env,mut host)=setup("<section id=outer><div id=container><b id=a>antes</b><script id=s></script><b id=b>despues</b></div><i id=outside>fuera</i></section>");
    host.set_current_script(Some(find(&env,"script")));
    run(&mut env,&mut host,r#"
        for(var i=1;i<=3;i++) document.write('<p class=w id=w'+i+'>linea '+i+'</p>');
    "#);
    host.set_current_script(None);
    let container=env.doc.element_by_id("container").unwrap();
    assert_ids(&env.doc,container,&["a","s","w1","w2","w3","b"]);
    for id in ["w1","w2","w3"] {assert_eq!(env.doc.parent(env.doc.element_by_id(id).unwrap()),Some(container));}
    assert_ids(&env.doc,env.doc.element_by_id("outer").unwrap(),&["container","outside"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn loading_writes_continue_fragmented_tags_unicode_entities_and_crlf() {
    let (mut env,mut host)=setup("<div id=a>antes</div><script id=s></script><div id=b>despues</div>");
    host.set_current_script(Some(find(&env,"script")));
    run(&mut env,&mut host,r#"
        document.write('<p id="uni');
        document.write('code">á•😀中 &am');
        document.write('p;\r');
        document.write('');
        document.write('\nfin</p><p id=two>');
        document.write('segunda</p>');
    "#);
    host.set_current_script(None);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s","unicode","two","b"]);
    assert_eq!(env.doc.text_content(env.doc.element_by_id("unicode").unwrap()),"á•😀中 &\nfin");
    assert_eq!(env.doc.text_content(env.doc.element_by_id("two").unwrap()),"segunda");
}

#[test]
fn document_write_follows_open_template_nodes_after_adoption() {
    let (mut env, mut host) = setup("<body></body>");
    let logs = run(&mut env, &mut host, r#"
        for (const move of ['child', 'fragment', 'host']) {
            const d = document.implementation.createHTMLDocument();
            const other = document.implementation.createHTMLDocument();
            d.open();
            d.write('<body><template id=t><div>A<span></span>');
            const t = d.getElementById('t');
            const fragment = t.content;
            const child = fragment.firstElementChild;
            other.adoptNode({ child, fragment, host: t }[move]);
            d.write('<b>B</b></div></template><i>C</i>');
            d.close();
            console.log(move, t.content === fragment, child.lastElementChild.textContent,
                        d.body.lastElementChild.textContent);
        }
        const d = document.implementation.createHTMLDocument();
        const other = document.implementation.createHTMLDocument();
        d.open();
        d.write('<body><template id=t><b id=b><p id=p>A');
        const fragment = d.getElementById('t').content;
        const p = fragment.querySelector('#p');
        other.adoptNode(p);
        d.write('</b>B</p></template><i>C</i>');
        d.close();
        console.log(p === fragment.querySelector('#p'), p.ownerDocument === fragment.ownerDocument,
                    p.innerHTML, d.body.lastElementChild.textContent);
    "#);
    assert_eq!(logs, ["child true B C", "fragment true B C", "host true B C", "true true <b id=\"b\">A</b>B C"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn template_stream_keeps_the_container_and_reference_after_adoption() {
    let (mut env, mut host) = setup("<body></body>");
    let logs = run(&mut env, &mut host, r#"
        (async () => {
            const template = document.createElement('template');
            template.innerHTML = '<i>C</i>';
            const contents = template.content;
            const reference = contents.firstChild;
            const writer = template.streamPrependHTMLUnsafe().getWriter();
            const other = document.implementation.createHTMLDocument();
            other.adoptNode(contents);
            await writer.write('<b>A');
            const b = contents.firstChild;
            const third = document.implementation.createHTMLDocument();
            third.adoptNode(template);
            await writer.write('B</b>');
            await writer.close();
            console.log(contents === template.content, b === contents.firstChild,
                        reference === contents.lastChild, template.innerHTML);
        })().catch(error => console.log(String(error)));
    "#);
    assert_eq!(logs, ["true true true <b>AB</b><i>C</i>"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn loading_nested_parser_scripts_write_before_outer_continuation() {
    let (mut env,mut host)=setup("<div id=a>antes</div><script id=s></script><div id=b>despues</div>");
    host.set_current_script(Some(find(&env,"script")));
    let logs=run(&mut env,&mut host,r#"
        window.sequence=[];
        document.write('<p id=w1>uno</p>');
        document.write('<script id=nested>sequence.push("inner");document.write("<i id=n1>interior 1</i>");document.write("<i id=n2>interior 2</i>");<\/script>');
        sequence.push('outer');
        document.write('<p id=w2>dos</p>');
        console.log(sequence.join(','));
    "#);
    host.set_current_script(None);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    assert_eq!(logs,["inner,outer"]);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s","w1","nested","n1","n2","w2","b"]);
}

#[test]
fn separate_loading_scripts_keep_separate_write_positions() {
    let (mut env,mut host)=setup("<div id=a></div><script id=s1></script><b id=b1></b><script id=s2></script><b id=b2></b>");
    for (script,prefix) in [("s1","x"),("s2","y")] {
        host.set_current_script(Some(env.doc.element_by_id(script).unwrap()));
        run(&mut env,&mut host,&format!("document.write('<i id={prefix}1></i>');document.write('<i id={prefix}2></i>');"));
        host.set_current_script(None);
    }
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s1","x1","x2","b1","s2","y1","y2","b2"]);
}

#[test]
fn script_created_parser_keeps_nested_writes_and_chunk_continuation() {
    let (mut env,mut host)=setup("<p id=old>old</p>");host.mark_loaded();
    run(&mut env,&mut host,r#"
        document.open();
        document.write('<main id=target><p id="one');
        document.write('">á•</p><script id=nested>document.write("<i id=inside>中</i>");<\/script>');
        document.write('<p id=two>segunda</p></main>');
        document.close();
    "#);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    assert_ids(&env.doc,env.doc.element_by_id("target").unwrap(),&["one","nested","inside","two"]);
    assert_eq!(env.doc.text_content(env.doc.element_by_id("one").unwrap()),"á•");
}

#[test]
fn script_created_parser_constructs_custom_elements_before_following_tokens() {
    let (mut env, mut host) = setup("<p>old page</p>");
    host.mark_loaded();
    let logs = run(&mut env, &mut host, r#"
        const trace = [];
        class XWritten extends HTMLElement {
            static observedAttributes = ['data-value'];
            constructor() {
                super();
                trace.push(`construct:${this.isConnected}:${this.attributes.length}:${document.getElementById('host').children.length}:${!!document.getElementById('following')}`);
                this.observer = new MutationObserver(() => {});
                this.observer.observe(this, {attributes: true, attributeOldValue: true});
            }
            attributeChangedCallback(name, old, value) {
                trace.push(`attribute:${this.isConnected}:${name}:${old}:${value}`);
                try { document.write('unexpected text'); } catch (e) { trace.push(e.name); }
            }
            connectedCallback() {
                trace.push(`connected:${this.children.length}:${!!document.getElementById('following')}`);
            }
        }
        customElements.define('x-written', XWritten);
        document.open();
        document.write('<div id=host><span></span><x-written data-value=yes><i></i></x-written><span id=following></span></div>');
        const written = document.querySelector('x-written');
        trace.push(written.observer.takeRecords().map(r => r.attributeName).join(','));
        trace.push(written.children.length);
        document.close();
        console.log(trace.join('|'));
    "#);
    assert_eq!(logs, ["construct:false:0:1:false|attribute:false:data-value:null:yes|InvalidStateError|connected:0:false|data-value|1"]);
    assert!(env.errors().is_empty(), "{:?}", env.errors());
}

#[test]
fn loading_writer_survives_microtasks_and_close_without_duplicate_load_events() {
    let (mut env,mut host)=setup("<div id=a></div><script id=s></script><div id=b></div>");
    host.set_current_script(Some(find(&env,"script")));
    run(&mut env,&mut host,r#"
        window.events=[];
        document.addEventListener('readystatechange',()=>events.push(document.readyState));
        document.addEventListener('DOMContentLoaded',()=>events.push('dom'));
        addEventListener('load',()=>events.push('load'));
        document.write('<section id=group><p id=one>uno</p>');
        document.open(); document.close();
        document.write('<p id=two>dos</p>');
        Promise.resolve().then(()=>{
            document.write('<p id=micro>á•😀中</p></section>');
        });
    "#);
    host.set_current_script(None);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s","group","b"]);
    assert_ids(&env.doc,env.doc.element_by_id("group").unwrap(),&["one","two","micro"]);
    let logs=run(&mut env,&mut host,"console.log(document.readyState,events.join(','))");
    assert_eq!(logs,["loading "]);
    host.document_ready(&mut env);host.run_jobs(&mut env);
    assert_eq!(run(&mut env,&mut host,"console.log(events.join(','))"),["interactive,dom,complete,load"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn loading_written_external_script_waits_for_outer_checkpoint_and_keeps_its_point() {
    let (mut env,mut host)=setup("<div id=a></div><script id=s></script><div id=b></div>");
    env.fetches.insert("https://example.test/writer.js".into(),(200,"text/javascript".into(),r#"
        sequence.push('external');
        document.write('<i id=inner1>á</i>');
        document.write('<i id=inner2>中</i>');
        Promise.resolve().then(()=>sequence.push('external-micro'));
    "#.into()));
    host.set_current_script(Some(find(&env,"script")));
    let logs=run(&mut env,&mut host,r#"
        window.sequence=[];
        document.write('<p id=one>uno</p><script id=external src=/writer.js><\/script><p id=suffix>cola</p>');
        sequence.push('outer');
        document.write('<p id=last>ultimo</p>');
        Promise.resolve().then(()=>{
            sequence.push('micro');
            document.write('<p id=micro>micro</p>');
        });
        console.log(sequence.join(','));
    "#);
    host.set_current_script(None);
    assert_eq!(logs,["outer"]);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","s","one","external","inner1","inner2","suffix","last","micro","b"]);
    assert_eq!(run(&mut env,&mut host,"console.log(sequence.join(','))"),["outer,micro,external,external-micro"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn script_created_stream_stays_open_across_checkpoints_and_runs_external_immediately() {
    let (mut env,mut host)=setup("<p id=old>old</p>");host.mark_loaded();
    env.fetches.insert("https://example.test/writer.js".into(),(200,"text/javascript".into(),r#"
        sequence.push('external');document.write('<i id=inside>中</i>');
    "#.into()));
    run(&mut env,&mut host,r#"
        window.sequence=[];document.open();
        document.write('<main id=target><p id=one>uno</p><script id=external src=/writer.js><\/script>');
        sequence.push('outer');
    "#);
    run(&mut env,&mut host,"document.write('<p id=two>dos</p></main>');document.close();console.log(sequence.join(','));");
    assert_ids(&env.doc,env.doc.element_by_id("target").unwrap(),&["one","external","inside","two"]);
    assert_eq!(run(&mut env,&mut host,"console.log(sequence.join(','))"),["external,outer"]);
    assert!(env.doc.element_by_id("old").is_none());
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

#[test]
fn fragment_stream_keeps_script_policy_and_order_when_scripts_write() {
    let (mut env,mut host)=setup("<div id=target></div><div id=inert></div>");
    run(&mut env,&mut host,r#"
        window.streamRuns=0;
        const writer=document.getElementById('target').streamAppendHTMLUnsafe({runScripts:true}).getWriter();
        writer.write('<p id=first>primero</p><script id=nested>streamRuns++;document.write("<i id=inner1>uno</i>");document.write("<i id=inner2>dos</i>");<\/script><p id=last>ultimo</p>').then(()=>writer.close());
        const inert=document.getElementById('inert').streamAppendHTMLUnsafe().getWriter();
        inert.write('<script id=unused>streamRuns+=100;<\/script><p id=untouched>no script</p>').then(()=>inert.close());
    "#);
    assert_ids(&env.doc,env.doc.element_by_id("target").unwrap(),&["first","nested","inner1","inner2","last"]);
    assert_ids(&env.doc,env.doc.element_by_id("inert").unwrap(),&["unused","untouched"]);
    assert_eq!(run(&mut env,&mut host,"console.log(streamRuns)"),["1"]);
    assert!(env.errors().is_empty(),"{:?}",env.errors());
}

/// The page's own content is parsed already when a script in its head writes.
fn head_page(scripts:&str,js:&[&str])->crate::tests::MockEnv {
    let (mut env,mut host)=setup(&format!("<head><title>t</title>{scripts}</head><body class=own data-own=1><p id=own>own</p></body>"));
    for (i,js) in js.iter().enumerate() {
        host.set_current_script(env.doc.element_by_id(&format!("s{i}")));
        run(&mut env,&mut host,js);
        host.set_current_script(None);
    }
    assert!(env.errors().is_empty(),"{:?}",env.errors());
    env
}

#[test]
fn body_content_written_in_the_head_goes_to_the_start_of_the_body() {
    let env=head_page("<script id=s0></script>",&["document.write('<style id=css></style> <div id=one>1</div><style id=late></style>');document.write('<b id=two>2</b>')"]);
    assert_ids(&env.doc,env.doc.head().unwrap(),&["s0","css"]);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["one","late","two","own"]);
}

#[test]
fn a_whole_document_written_in_the_head_becomes_the_page() {
    let env=head_page("<script id=s0></script>",&["document.open('text/html','replace');document.write('<!doctype html><html><head><meta id=m></head><body class=ad data-ad=1><div id=one>1</div></body></html>');document.close()"]);
    assert_ids(&env.doc,env.doc.head().unwrap(),&["s0","m"]);
    let body=env.doc.body().unwrap();
    assert_ids(&env.doc,body,&["one","own"]);
    assert_eq!((env.doc.attr(body,"class"),env.doc.attr(body,"data-ad"),env.doc.attr(body,"data-own")),(Some("ad"),Some("1"),Some("1")));
}

#[test]
fn writes_of_several_head_scripts_keep_their_order_in_the_body() {
    let env=head_page("<script id=s0></script><script id=s1></script>",&["document.write('<i id=a>a</i>text')","document.write('<i id=b>b</i>')"]);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["a","b","own"]);
    assert_eq!(env.doc.text_content(env.doc.body().unwrap()),"atextbown");
}

#[test]
fn head_content_written_in_the_head_stays_there() {
    let env=head_page("<script id=s0></script><link id=l>",&["document.write('<meta id=m><!--c--></p></head><title id=t2>x</title>')"]);
    assert_ids(&env.doc,env.doc.head().unwrap(),&["s0","m","t2","l"]);
    assert_ids(&env.doc,env.doc.body().unwrap(),&["own"]);
}

//! Real top-level context ownership. Only owned messages cross content threads.
//! A reservation stays tied to a UI creation request; closed contexts never
//! reopen and commands queued before attachment preserve source order.
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc::Sender};
use rabbithole_engine::net::{Initiator, Request, Url};
use rabbithole_engine::script::{WindowContext, WindowHost, WindowInfo, WindowMessage, WindowOpenRequest, WindowPolicy};
use rabbithole_engine::LocalStorage;
use super::content::{FromContent, Inbox, Sink, ToContent};
use super::app_links;
use super::ipc::sites;
use super::popup::{Blocked, Presses};
use super::popup::LINK_ACTIVATION;
use super::tab::ACTIVATION;

const MAX_CONTEXTS: usize = 256;
const MAX_PENDING: usize = 256;
const MAX_NAME_BYTES: usize = 8192;
const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONTEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_GLOBAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_GLOBAL_COMMANDS: usize = 4096;
const MAX_URL_BYTES: usize = 64 * 1024;

/// A tab's `sessionStorage`. It lasts as long as the tab, whatever happens to
/// the tab's content thread or renderer, and is never written to disk.
pub type Session = Arc<Mutex<LocalStorage>>;

#[derive(Clone, Debug)]
pub struct BlankOrigin {
    pub origin: String,
    pub key: String,
    pub file_origin: bool,
    pub base_url: Url,
    pub policy: WindowPolicy,
    /// The key of the process of the document that made it, by the browser's
    /// record: an opaque origin does not say. It stays in the browser.
    pub creator: Option<String>,
}
/// What a content worker asks of the context owner. In the browser process
/// the owner is [`BrowsingContexts`] itself; in a renderer process these
/// calls go over IPC to the browser, which runs them against the registry for
/// the (tab, epoch) the renderer was given.
pub trait ContextBackend: Send + Sync {
    fn ready(&self, id: u64, tab: u64, epoch: u64);
    fn acknowledge(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool;
    fn prepare_blank(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool;
    fn allow_javascript(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool;
    fn host(&self, id: u64, tab: u64, epoch: u64) -> Arc<dyn WindowHost>;
}

#[derive(Clone)]
enum Backend {
    Local(Arc<BrowsingContexts>),
    Remote(Arc<dyn ContextBackend>),
}

#[derive(Clone)]
pub struct WindowBinding {
    backend: Backend,
    /// Shared with the handle for this epoch in the browser only.
    pub(super) loads: Option<super::content::LoadQueue>,
    pub id: u64,
    pub initial_blank: bool,
    tab: u64,
    epoch: u64,
}
impl WindowBinding {
    /// A binding whose context owner lives in another process.
    pub fn remote(backend: Arc<dyn ContextBackend>, id: u64, initial_blank: bool, tab: u64, epoch: u64) -> WindowBinding {
        WindowBinding { loads: None, backend: Backend::Remote(backend), id, initial_blank, tab, epoch }
    }
    /// The document in this window has these policies too, whether it said so
    /// or not.
    pub fn add_policy(&self, policy: WindowPolicy) {
        let Some(registry) = self.registry() else { return };
        if let Some(r) = registry.state.lock().unwrap().records.get_mut(&self.id).filter(|r| r.owner == Some((self.tab, self.epoch))) {
            r.info.policy.add(policy);
        }
    }
    /// The registry, when it is in this process (the browser side).
    pub fn registry(&self) -> Option<&Arc<BrowsingContexts>> {
        match &self.backend { Backend::Local(registry) => Some(registry), Backend::Remote(_) => None }
    }
    pub fn context(&self) -> WindowContext {
        match &self.backend {
            Backend::Local(registry) => WindowContext { id: self.id, host: Arc::new(RendererWindowHost { registry: registry.clone(), id: self.id, tab: self.tab, epoch: self.epoch }) },
            Backend::Remote(backend) => WindowContext { id: self.id, host: backend.host(self.id, self.tab, self.epoch) },
        }
    }
    pub fn ready(&self) {
        match &self.backend { Backend::Local(r) => r.ready(self.id, self.tab, self.epoch), Backend::Remote(b) => b.ready(self.id, self.tab, self.epoch) }
    }
    pub fn acknowledge(&self, ticket: u64) -> bool {
        match &self.backend { Backend::Local(r) => r.acknowledge(self.id, self.tab, self.epoch, ticket), Backend::Remote(b) => b.acknowledge(self.id, self.tab, self.epoch, ticket) }
    }
    /// Apply the blank document the browser prepared for command `ticket`.
    pub fn prepare_blank(&self, ticket: u64) -> bool {
        match &self.backend { Backend::Local(r) => r.prepare_blank(self.id, self.tab, self.epoch, ticket), Backend::Remote(b) => b.prepare_blank(self.id, self.tab, self.epoch, ticket) }
    }
    pub fn allow_javascript(&self, ticket: u64) -> bool {
        match &self.backend { Backend::Local(r) => r.allow_javascript(self.id, self.tab, self.epoch, ticket), Backend::Remote(b) => b.allow_javascript(self.id, self.tab, self.epoch, ticket) }
    }
    /// The content for this binding ended (browser side bookkeeping; a
    /// renderer process leaves it to the browser, which sees the exit).
    pub fn renderer_gone(&self) {
        if let Backend::Local(r) = &self.backend { r.renderer_gone(self.id, self.tab, self.epoch); }
    }
}
struct Record {
    info: WindowInfo,
    group: u64,
    script_opened: bool,
    owner: Option<(u64,u64)>,
    creator_owner: (u64,u64),
    route: Option<Sender<Inbox>>,
    site_routing: bool,
    /// The key of the process `owner` runs in, under the site process model.
    site: Option<String>,
    handoff: Option<u64>,
    ready: bool,
    queued: VecDeque<ToContent>,
    focus_when_attached: bool,
    focus_notified: bool,
    /// The tab whose page asked for the focus last.
    focus_asked_by: Option<u64>,
    creation_notified: bool,
    /// The press that opened it asked for a tab in front.
    front: bool,
    /// When that press was, until something else took it back.
    press: Option<std::time::Instant>,
    pending: BTreeMap<u64, Pending>,
    pending_bytes: usize,
    /// What the last acknowledged command may apply, once.
    prepared: Option<Prepared>,
}
struct Prepared { ticket: u64, blank: Option<BlankOrigin>, javascript: Option<String> }
/// `shown`: a document was shown when the command came, which is for that one.
struct Pending { bytes:usize, owner:Option<(u64,u64)>, blank:Option<BlankOrigin>, javascript:Option<String>, shown:bool }
/// What left a window's queue without being sent, still counted in the totals.
#[derive(Default)]
#[must_use]
struct Dropped { bytes:usize, commands:usize }
#[derive(Default)]
struct State { next:u64, opaque:u64, ticket:u64, pending_bytes:usize, pending_commands:usize, creations:usize, records:BTreeMap<u64,Record>, sessions:BTreeMap<u64,Session>, presses:BTreeMap<u64,Arc<Presses>>, blocked:BTreeMap<u64,Blocked>, seeds:BTreeMap<u64,LocalStorage>, session_total:Arc<rabbithole_engine::SessionTotal> }
pub struct BrowsingContexts { state: Mutex<State>, sink: Sink, nonce: u64 }
impl BrowsingContexts {
    pub fn new(sink: Sink) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self { state: Mutex::new(State::default()), sink, nonce: NEXT.fetch_add(1,Ordering::Relaxed) })
    }
    fn opaque(&self, state: &mut State) -> String { state.opaque += 1; format!("opaque:{}:{}",self.nonce,state.opaque) }
    fn blank() -> Url { Url::parse_absolute("about:blank").unwrap() }
    #[cfg(test)]
    pub fn reserve_tab(self: &Arc<Self>, tab: u64, epoch: u64) -> WindowBinding { self.reserve_tab_in(tab, epoch, None) }
    /// `site`: the key of the process the tab will run in, under the site
    /// process model.
    pub fn reserve_tab_in(self: &Arc<Self>, tab: u64, epoch: u64, site: Option<&str>) -> WindowBinding {
        let mut s=self.state.lock().unwrap();
        let known=s.records.iter().find(|(_,r)|!r.info.closed&&r.owner.is_some_and(|(owner,_)|owner==tab)).map(|(&id,_)|id);
        if let Some(id)=known {
            if Self::leaves_site(&s.records[&id],site){self.leave_document(&mut s,id);}
            let r=s.records.get_mut(&id).unwrap();
            r.owner=Some((tab,epoch));r.route=None;r.ready=false;r.site=site.map(str::to_string);
            return WindowBinding{loads:Some(Default::default()),backend:Backend::Local(self.clone()),id,initial_blank:false,tab,epoch};
        }
        if s.records.len()>4096{s.records.retain(|_,r|!r.info.closed||r.owner.is_some()||!r.pending.is_empty()||r.creation_notified);}
        s.next+=1;let id=s.next;let key=self.opaque(&mut s);
        s.records.insert(id,Record { prepared:None, info:WindowInfo { url:Self::blank(),base_url:Self::blank(),origin:"null".into(),origin_key:key,file_origin:false,opener:None,closed:false,name:String::new(),policy:Default::default() }, group:id,script_opened:false,owner:Some((tab,epoch)),creator_owner:(tab,epoch),route:None,site_routing:false,site:site.map(str::to_string),handoff:None,ready:false,queued:VecDeque::new(),focus_when_attached:false,focus_notified:false,focus_asked_by:None,creation_notified:false,front:false,press:None,pending:BTreeMap::new(),pending_bytes:0 });
        WindowBinding { loads:Some(Default::default()),backend:Backend::Local(self.clone()),id,initial_blank:false,tab,epoch }
    }
    /// Does the window go to a process of another site? One without a site is
    /// private to its document: the next one there is always another.
    fn leaves_site(r:&Record,site:Option<&str>)->bool{
        r.site.as_deref()!=site||site.is_some_and(|site|sites::is_opaque(site)||site==sites::FILE)
    }
    /// The window leaves its document for the process of another site. Nothing
    /// there speaks for that document, and what was sent to it ends here. What
    /// follows a navigation that moves the window is for the next document, as
    /// is what came while none was shown.
    fn leave_document(&self,s:&mut State,id:u64){
        let key=self.opaque(s);
        let (bytes,count)={let r=s.records.get_mut(&id).unwrap();
            r.info.url=Self::blank();r.info.base_url=Self::blank();r.info.origin="null".into();r.info.origin_key=key;r.info.file_origin=false;r.prepared=None;
            if r.handoff.is_some(){return;}
            let Record{queued,pending,..}=r;let (mut bytes,mut count)=(0,0);
            queued.retain(|command|{
                let ticket=Self::ticket_of(command);
                if pending.get(&ticket).is_some_and(|p|!p.shown&&p.javascript.is_none()){return true;}
                if let Some(p)=pending.remove(&ticket){bytes+=p.bytes;count+=1;}
                false
            });
            r.pending_bytes-=bytes;(bytes,count)
        };s.pending_bytes-=bytes;s.pending_commands-=count;
    }
    #[cfg(test)]
    pub fn popup_binding(self: &Arc<Self>, id:u64, tab:u64, epoch:u64) -> Option<WindowBinding> { self.popup_binding_in(id, tab, epoch, None) }
    /// UI adopts an already reserved popup, never a second context identity.
    pub fn popup_binding_in(self: &Arc<Self>, id:u64, tab:u64, epoch:u64, site: Option<&str>) -> Option<WindowBinding> {
        let mut s=self.state.lock().unwrap();let r=s.records.get_mut(&id)?;
        if r.info.closed || !r.script_opened || r.owner.is_some() { return None; }
        r.owner=Some((tab,epoch));r.site=site.map(str::to_string);
        if let Some(seed)=s.seeds.remove(&id){s.sessions.insert(tab,Arc::new(Mutex::new(seed)));}
        Some(WindowBinding {loads:Some(Default::default()),backend:Backend::Local(self.clone()),id,initial_blank:true,tab,epoch})
    }
    /// The `sessionStorage` of `tab`, created empty when it has none.
    pub fn session(&self,tab:u64)->Session{
        let mut s=self.state.lock().unwrap();let total=s.session_total.clone();
        s.sessions.entry(tab).or_insert_with(||Arc::new(Mutex::new(LocalStorage::session(total)))).clone()
    }
    pub fn sessions(&self)->Vec<Session>{self.state.lock().unwrap().sessions.values().cloned().collect()}
    /// The tab closed.
    pub fn end_session(&self,tab:u64){let mut s=self.state.lock().unwrap();s.sessions.remove(&tab);s.presses.remove(&tab);s.blocked.remove(&tab);}
    /// The record of the user's presses in `tab`.
    pub fn presses(&self,tab:u64)->Arc<Presses>{self.state.lock().unwrap().presses.entry(tab).or_default().clone()}
    /// The windows blocked in `tab` since the last call.
    pub fn take_blocked(&self,tab:u64)->Blocked{self.state.lock().unwrap().blocked.remove(&tab).unwrap_or_default()}
    /// Did the press that opened `id` ask for a tab in front?
    pub fn front(&self,id:u64)->bool{self.state.lock().unwrap().records.get(&id).is_some_and(|r|r.front)}
    /// The press that opened `id`.
    pub fn press_at(&self,id:u64)->Option<std::time::Instant>{self.state.lock().unwrap().records.get(&id)?.press}
    pub(crate) fn attach(&self,id:u64,tab:u64,epoch:u64,tx:Sender<Inbox>,site_routing:bool) {
        let mut s=self.state.lock().unwrap();let Some(r)=s.records.get_mut(&id)else{return};
        if !r.info.closed&&r.owner==Some((tab,epoch)){r.route=Some(tx);r.site_routing=site_routing;let dropped=Self::dispatch(r);Self::release(&mut s,dropped);}
    }
    /// No external commands run until the initial/replacement document exists.
    pub(crate) fn ready(&self,id:u64,tab:u64,epoch:u64){
        let focus={let mut s=self.state.lock().unwrap();let Some(r)=s.records.get_mut(&id)else{return};
            if r.info.closed||r.owner!=Some((tab,epoch))||r.ready{return;}
            r.ready=true;
            let dropped=Self::dispatch(r);
            let notify=r.focus_when_attached&&!r.focus_notified;r.focus_notified|=notify;
            Self::release(&mut s,dropped);notify
        };
        if focus{(self.sink)(tab,epoch,FromContent::FocusContext(id));}
    }
    pub(crate) fn acknowledge(&self,id:u64,tab:u64,epoch:u64,ticket:u64)->bool{
        let mut s=self.state.lock().unwrap();let (bytes,current,dropped)={let Some(r)=s.records.get_mut(&id)else{return false};
            if r.pending.get(&ticket).is_none_or(|p|p.owner!=Some((tab,epoch))){return false;}
            let p=r.pending.remove(&ticket).unwrap();r.pending_bytes-=p.bytes;
            let current=!r.info.closed&&r.owner==Some((tab,epoch));
            r.prepared=current.then_some(Prepared{ticket,blank:p.blank,javascript:p.javascript});
            let dropped=if current{Self::dispatch(r)}else{Dropped::default()};
            (p.bytes,current,dropped)
        };s.pending_bytes-=bytes;s.pending_commands-=1;Self::release(&mut s,dropped);current
    }

    /// Keep later context commands in the browser until the new document is
    /// installed. The original process has never received this command.
    pub(crate) fn claim_handoff(&self, id: u64, tab: u64, epoch: u64, ticket: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let owner = Some((tab, epoch));
        let Some(record) = state.records.get_mut(&id).filter(|r| !r.info.closed && r.owner == owner && r.handoff.is_none()) else { return false };
        let Some(pending) = record.pending.get_mut(&ticket).filter(|p| p.owner == owner) else { return false };
        pending.owner = None;
        record.ready = false;
        record.handoff = Some(ticket);
        true
    }

    pub(crate) fn send_handoff(&self, id: u64, tab: u64, epoch: u64, command: ToContent) -> bool {
        let ticket = Self::ticket_of(&command);
        let mut state = self.state.lock().unwrap();
        let owner = Some((tab, epoch));
        let Some(record) = state.records.get_mut(&id) else { return false };
        if record.info.closed || !record.site_routing || record.owner != owner || record.handoff != Some(ticket) { return false; }
        let Some(pending) = record.pending.get_mut(&ticket).filter(|p| p.owner.is_none()) else { return false };
        if record.route.as_ref().is_some_and(|tx| tx.send(Inbox::ContextHandoff(command)).is_ok()) {
            record.handoff = None;
            record.ready = false;
            pending.owner = owner;
            true
        } else {
            false
        }
    }

    pub(crate) fn cancel_handoff(&self, id: u64, tab: u64, epoch: u64, ticket: u64) {
        let mut state = self.state.lock().unwrap();
        let Some(record) = state.records.get_mut(&id) else { return };
        if record.handoff != Some(ticket) { return; }
        record.handoff = None;
        let Some(pending) = record.pending.remove(&ticket) else { return };
        record.pending_bytes -= pending.bytes;
        // If admission refused the move, the old document can still accept
        // commands. A failed replacement will instead report its own crash.
        let mut dropped = Dropped::default();
        if !record.info.closed && record.owner == Some((tab, epoch)) && record.route.is_some() {
            record.ready = true;
            dropped = Self::dispatch(record);
        }
        state.pending_bytes -= pending.bytes;
        state.pending_commands -= 1;
        Self::release(&mut state, dropped);
    }
    pub(crate) fn renderer_gone(&self,id:u64,tab:u64,epoch:u64){
        let mut s=self.state.lock().unwrap();let (bytes,count)={let Some(r)=s.records.get_mut(&id)else{return};
            let tickets:Vec<_>=r.pending.iter().filter(|(_,p)|p.owner==Some((tab,epoch))).map(|(&ticket,_)|ticket).collect();
            let mut bytes=0;let count=tickets.len();for ticket in tickets{bytes+=r.pending.remove(&ticket).unwrap().bytes;}
            r.pending_bytes-=bytes;
            if r.owner==Some((tab,epoch)){r.route=None;r.ready=false;r.prepared=None;}(bytes,count)
        };s.pending_bytes-=bytes;s.pending_commands-=count;
    }
    fn clear_unsent(s:&mut State,id:u64){
        let (bytes,count)={let Some(r)=s.records.get_mut(&id)else{return};
            let tickets:Vec<_>=r.pending.iter().filter(|(_,p)|p.owner.is_none()).map(|(&ticket,_)|ticket).collect();let count=tickets.len();let mut bytes=0;
            for ticket in tickets{bytes+=r.pending.remove(&ticket).unwrap().bytes;}r.pending_bytes-=bytes;r.queued.clear();r.handoff=None;(bytes,count)
        };s.pending_bytes-=bytes;s.pending_commands-=count;
    }
    pub(crate) fn detach(&self,id:u64,tab:u64,epoch:u64) {
        let mut s=self.state.lock().unwrap();let current=s.records.get(&id).is_some_and(|r|r.owner==Some((tab,epoch)));
        if current{Self::clear_unsent(&mut s,id);let r=s.records.get_mut(&id).unwrap();r.info.closed=true;r.route=None;r.ready=false;r.owner=None;}
    }
    pub fn creation_consumed(&self,id:u64){let mut s=self.state.lock().unwrap();let notify=s.records.get(&id).is_some_and(|r|r.creation_notified);if notify{s.records.get_mut(&id).unwrap().creation_notified=false;s.creations-=1;}}
    /// The tab that asked (none: the context is new).
    pub fn focus_consumed(&self,id:u64)->Option<u64>{let mut s=self.state.lock().unwrap();let r=s.records.get_mut(&id)?;r.focus_notified=false;r.focus_asked_by.take()}
    /// Trusted UI inspection; script receives only a renderer-leased adapter.
    pub fn info(&self,id:u64)->Option<WindowInfo>{self.state.lock().unwrap().records.get(&id).map(|r|r.info.clone())}
    pub fn owner(&self,id:u64)->Option<(u64,u64)>{self.state.lock().unwrap().records.get(&id).and_then(|r|r.owner)}
    pub fn creator_tab(&self,id:u64)->Option<u64>{self.creator(id).map(|(tab,_)|tab)}
    pub(crate) fn creator(&self,id:u64)->Option<(u64,u64)>{self.state.lock().unwrap().records.get(&id).map(|r|r.creator_owner)}
    /// The blank document prepared for `ticket`.
    pub(crate) fn prepared_seed(&self,id:u64,ticket:u64)->Option<BlankOrigin>{
        let s=self.state.lock().unwrap();let p=s.records.get(&id)?.prepared.as_ref()?;
        if p.ticket!=ticket{return None;}p.blank.clone()
    }
    pub(crate) fn prepare_blank(&self,id:u64,tab:u64,epoch:u64,ticket:u64)->bool{
        let mut s=self.state.lock().unwrap();let Some(r)=s.records.get_mut(&id)else{return false};
        if r.info.closed||r.owner!=Some((tab,epoch)){return false;}
        let Some(seed)=r.prepared.as_mut().filter(|p|p.ticket==ticket).and_then(|p|p.blank.take())else{return false};
        r.info.url=Self::blank();r.info.origin=seed.origin;r.info.origin_key=seed.key;r.info.file_origin=seed.file_origin;r.info.base_url=seed.base_url;r.info.policy=seed.policy;true
    }
    pub(crate) fn allow_javascript(&self,id:u64,tab:u64,epoch:u64,ticket:u64)->bool{
        let mut s=self.state.lock().unwrap();let Some(r)=s.records.get_mut(&id)else{return false};
        if r.info.closed||r.owner!=Some((tab,epoch)){return false;}
        r.prepared.as_mut().filter(|p|p.ticket==ticket).and_then(|p|p.javascript.take()).is_some_and(|key|key==r.info.origin_key)
    }
    pub fn same_document_url(&self,id:u64,url:Url){let mut s=self.state.lock().unwrap();if let Some(r)=s.records.get_mut(&id){if !r.info.closed{r.info.url=url;}}}
    fn related(s:&State,source:u64,target:u64)->bool{
        matches!((s.records.get(&source),s.records.get(&target)),(Some(a),Some(b)) if !a.info.closed&&!b.info.closed&&a.group==b.group)
    }
    fn url_bytes(url:&Url)->usize{url.scheme.len().saturating_add(url.host.len()).saturating_add(url.path.len()).saturating_add(url.query.as_ref().map_or(0,String::len)).saturating_add(url.fragment.as_ref().map_or(0,String::len)).saturating_add(url.username.len()).saturating_add(url.password.len())}
    fn allowed_url(url:&Url)->bool{Self::url_bytes(url)<=MAX_URL_BYTES&&(matches!(url.scheme.as_str(),"http"|"https"|"data"|"javascript")||url.is_blank_document())}
    fn app_url(url:&Url)->bool{app_links::taken(url)&&Self::url_bytes(url)<=MAX_URL_BYTES}
    fn ticket_of(command:&ToContent)->u64{match command{ToContent::ContextNavigate{ticket,..}|ToContent::ContextMessage{ticket,..}=>*ticket,_=>unreachable!("only context commands are queued")}}
    /// Is this a message for another document than the one the window shows?
    fn misaddressed(record: &Record, command: &ToContent) -> bool {
        matches!(command, ToContent::ContextMessage { message, .. }
            if message.target_origin_key.as_ref().is_some_and(|key| *key != record.info.origin_key))
    }
    /// Give back what `dispatch` dropped.
    fn release(state: &mut State, dropped: Dropped) {
        state.pending_bytes -= dropped.bytes;
        state.pending_commands -= dropped.commands;
    }
    /// Send what waits to the document the window shows. A message addressed
    /// to another origin ends here: its process is not given it to refuse.
    fn dispatch(record: &mut Record) -> Dropped {
        let mut dropped = Dropped::default();
        if record.handoff.is_some() { return dropped; }
        let Some(owner) = record.owner.filter(|_| record.ready && !record.info.closed) else { return dropped };
        let Some(tx) = record.route.clone() else { return dropped };
        // Site processes must check the next navigation before any commands
        // behind it can leave the browser. The rest can use the existing FIFO.
        if record.site_routing && record.pending.values().any(|p| p.owner == Some(owner)) { return dropped; }
        while let Some(command) = record.queued.pop_front() {
            let ticket = Self::ticket_of(&command);
            if Self::misaddressed(record, &command) {
                let bytes = record.pending.remove(&ticket).unwrap().bytes;
                record.pending_bytes -= bytes;
                dropped.bytes += bytes;
                dropped.commands += 1;
                continue;
            }
            match tx.send(Inbox::Ui(command)) {
                Ok(()) => record.pending.get_mut(&ticket).unwrap().owner = Some(owner),
                Err(std::sync::mpsc::SendError(Inbox::Ui(command))) => {
                    record.queued.push_front(command);
                    record.route = None;
                    record.ready = false;
                    break;
                }
                Err(_) => unreachable!(),
            }
            if record.site_routing { break; }
        }
        dropped
    }
    fn enqueue(s:&mut State,target:u64,bytes:usize,blank:Option<BlankOrigin>,javascript:Option<String>,command:impl FnOnce(u64)->ToContent)->bool{
        let Some(r)=s.records.get(&target)else{return false};
        if r.info.closed||r.pending.len()>=MAX_PENDING||bytes>MAX_CONTEXT_BYTES.saturating_sub(r.pending_bytes)||bytes>MAX_GLOBAL_BYTES.saturating_sub(s.pending_bytes)||s.pending_commands>=MAX_GLOBAL_COMMANDS{return false;}
        let Some(ticket)=s.ticket.checked_add(1)else{return false};s.ticket=ticket;s.pending_bytes+=bytes;s.pending_commands+=1;
        let r=s.records.get_mut(&target).unwrap();r.pending_bytes+=bytes;let shown=r.ready;r.pending.insert(ticket,Pending{bytes,owner:None,blank,javascript,shown});
        r.queued.push_back(command(ticket));
        let dropped=Self::dispatch(r);
        // (Whoever sends it is not told of what became of it.)
        Self::release(s,dropped);
        true
    }
    /// The request of the document `from` for `url`.
    fn request_of(from:&WindowInfo,url:Url,noreferrer:bool)->Request{
        let mut request=Request::get(url);
        // An inherited blank still has a real initiator even though its URL is
        // opaque. Keep that origin separate from the permitted referrer.
        request.set_client(Initiator::page(&from.origin).unwrap_or_else(||Initiator::Opaque(Initiator::of(&from.url).creator().cloned())));
        request.referer=if from.url.is_http(){Some(from.url.clone())}else{Url::parse_absolute(&format!("{}/",from.origin))};
        if noreferrer {request.referrer_policy=rabbithole_engine::net::ReferrerPolicy::NoReferrer;}
        request
    }
    fn navigate_locked(s:&mut State,source:u64,target:u64,url:Url,replace:bool,noreferrer:bool,base_override:Option<&Url>)->bool{
        if !Self::related(s,source,target)||!Self::allowed_url(&url){return false;}
        let from=s.records[&source].info.clone();let to=&s.records[&target].info;
        if url.scheme=="javascript"&&from.origin_key!=to.origin_key{return false;}
        let blank=if url.is_blank_document(){Some(BlankOrigin{origin:from.origin.clone(),key:from.origin_key.clone(),file_origin:from.file_origin,base_url:base_override.unwrap_or(&from.base_url).clone(),policy:from.policy.clone().for_navigation(),creator:s.records[&source].site.clone()})}else{None};
        let javascript_origin=if url.scheme=="javascript"{Some(from.origin_key.clone())}else{None};
        let request=Self::request_of(&from,url,noreferrer);
        let bytes=Self::url_bytes(&request.url)
            .saturating_add(request.referer.as_ref().map_or(0,Self::url_bytes))
            .saturating_add(request.client().creator().map_or(0,Self::url_bytes))
            .saturating_add(javascript_origin.as_ref().map_or(0,String::len))
            .saturating_add(blank.as_ref().map_or(0,|seed|Self::url_bytes(&seed.base_url).saturating_add(seed.origin.len()).saturating_add(seed.key.len()).saturating_add(seed.policy.bytes())))
            .saturating_add(512);
        let (seed,key)=(blank.clone(),javascript_origin.clone());
        Self::enqueue(s,target,bytes,seed,key,|ticket|ToContent::ContextNavigate{id:target,ticket,request,replace,blank,javascript_origin})
    }
}
struct RendererWindowHost { registry:Arc<BrowsingContexts>,id:u64,tab:u64,epoch:u64 }
impl RendererWindowHost {
    fn valid(&self,state:&State,source:u64)->bool {
        source==self.id&&state.records.get(&source).is_some_and(|r|!r.info.closed&&r.owner==Some((self.tab,self.epoch)))
    }
}
impl WindowHost for RendererWindowHost {
    fn open(&self,mut request:WindowOpenRequest)->Option<u64>{
        // The window opens, or is found, but does not go there.
        if request.url.as_ref().is_some_and(super::shows_data){request.url=None;}
        let mut s=self.registry.state.lock().unwrap();
        if s.records.len()>4096{s.records.retain(|_,r|!r.info.closed||r.owner.is_some()||!r.pending.is_empty()||r.creation_notified);}
        if !self.valid(&s,request.source){return None;}
        let source=s.records.get(&request.source)?;
        if source.info.closed||source.info.origin!=request.source_origin||request.name.len()>MAX_NAME_BYTES||BrowsingContexts::url_bytes(&request.source_base_url)>MAX_URL_BYTES||request.url.as_ref().is_some_and(|url|!BrowsingContexts::allowed_url(url)&&!BrowsingContexts::app_url(url)){return None;}
        // (It may have more policies than when it started, never fewer.)
        s.records.get_mut(&request.source)?.info.policy.add(request.policy.clone());
        let source=s.records.get(&request.source)?;
        let group=source.group;let owner=source.owner?;let source_info=source.info.clone();let source_origin=source_info.origin.clone();
        // A link to another program needs no window, whatever the name: the
        // browser asks the user, with the page still there.
        if let Some(url)=request.url.as_ref().filter(|url|BrowsingContexts::app_url(url)){
            let asked=BrowsingContexts::request_of(&source_info,url.clone(),request.noreferrer);
            drop(s);
            (self.registry.sink)(owner.0,owner.1,FromContent::OpenTab(asked));
            return None;
        }
        let special=request.name.to_ascii_lowercase();
        let existing=if matches!(special.as_str(),"_self"|"_top"|"_parent"){Some(request.source)}else if !request.noopener&&special!="_blank"&&!request.name.is_empty(){s.records.iter().find(|(_,r)|!r.info.closed&&r.group==group&&r.info.name==request.name).map(|(&id,_)|id)}else{None};
        if let Some(id)=existing{
            if let Some(url)=request.url{if !BrowsingContexts::navigate_locked(&mut s,request.source,id,url,false,request.noreferrer,Some(&request.source_base_url)){return None;}}
            return Some(id);
        }
        if s.creations>=MAX_CONTEXTS||s.records.values().filter(|r|!r.info.closed).count()>=MAX_CONTEXTS{return None;}
        // A new window takes a press of the user in this tab, and spends it.
        // A page that was busy hears of the press later than the browser: while
        // its own activation lasts it has the time a link has, and as with a link
        // the late tab stays behind.
        let within=if request.activated{LINK_ACTIVATION}else{ACTIVATION};
        let Some(press)=s.presses.get(&owner.0).and_then(|presses|presses.take(within)) else{
            let blocked=request.url.filter(Url::is_http).map(|url|BrowsingContexts::request_of(&source_info,url,request.noreferrer));
            // One message until the tab has read it, however often the page asks.
            let first=!s.blocked.contains_key(&owner.0);s.blocked.entry(owner.0).or_default().add(1,blocked);
            drop(s);
            if first{(self.registry.sink)(owner.0,owner.1,FromContent::PopupBlocked(None));}
            return None;
        };
        s.next+=1;let id=s.next;
        let name=if special=="_blank"{String::new()}else{request.name};
        s.records.insert(id,Record{prepared:None,info:WindowInfo{url:BrowsingContexts::blank(),base_url:request.source_base_url.clone(),origin:source_info.origin,origin_key:source_info.origin_key,file_origin:source_info.file_origin,opener:if request.noopener{None}else{Some(request.source)},closed:false,name,policy:source_info.policy.for_new_window()},group:if request.noopener{id}else{group},script_opened:true,owner:None,creator_owner:owner,route:None,site_routing:false,site:None,handoff:None,ready:false,queued:VecDeque::new(),focus_when_attached:true,focus_notified:false,focus_asked_by:None,creation_notified:true,front:!press.background&&press.at.elapsed()<ACTIVATION,press:Some(press.at),pending:BTreeMap::new(),pending_bytes:0});
        if let Some(url)=request.url.filter(|url|!url.is_blank_document()){
            // noopener changes familiarity only after the creation navigation.
            let old=s.records[&id].group;s.records.get_mut(&id).unwrap().group=group;
            let success=BrowsingContexts::navigate_locked(&mut s,request.source,id,url,false,request.noreferrer,Some(&request.source_base_url));
            s.records.get_mut(&id).unwrap().group=old;
            if !success{s.records.remove(&id);return None;}
        }
        s.creations+=1;
        // With an opener the new tab starts with a copy of this tab's area for
        // the opener's origin, taken now: later writes stay apart. It is made
        // without holding the registry.
        let origin=if source_info.file_origin{"file://".to_string()}else{source_origin};
        let area=s.sessions.get(&owner.0).filter(|_|!request.noopener&&origin!="null").cloned();
        drop(s);
        if let Some(area)=area{
            let copy=area.lock().unwrap_or_else(|poisoned|poisoned.into_inner()).copy_origin(&origin);
            let mut s=self.registry.state.lock().unwrap();
            // Closed meanwhile: no tab will come for it.
            if s.records.get(&id).is_some_and(|record|!record.info.closed){s.seeds.insert(id,copy);}
        }
        (self.registry.sink)(owner.0,owner.1,FromContent::OpenContext(id));Some(id)
    }
    fn info(&self,id:u64)->Option<WindowInfo>{
        let s=self.registry.state.lock().unwrap();if !self.valid(&s,self.id){return None;}
        let own=s.records.get(&self.id)?;let r=s.records.get(&id)?;
        // Only its own group (closed members too, `closed` stays readable), and of another origin only that and the opener.
        if id!=self.id&&r.group!=own.group{return None;}
        let mut info=WindowInfo{policy:Default::default(),..r.info.clone()};
        if id==self.id{info.policy=r.info.policy.clone();}
        if id!=self.id&&info.origin_key!=own.info.origin_key{info.url=BrowsingContexts::blank();info.base_url=BrowsingContexts::blank();info.origin="null".into();info.origin_key=String::new();info.name=String::new();}
        Some(info)
    }
    fn navigate(&self,source:u64,target:u64,url:Url,replace:bool)->bool{let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source){return false;}
        if app_links::taken(&url){
            if !BrowsingContexts::related(&s,source,target)||!BrowsingContexts::app_url(&url){return false;}
            let asked=BrowsingContexts::request_of(&s.records[&source].info,url,false);
            // The page asks, not the window it names. One it opened only for
            // this has no use: it goes, and its press is the page's again.
            let window=&s.records[&target];
            let empty=target!=source&&window.script_opened&&window.info.url.is_blank_document()&&window.pending.is_empty();
            let press=window.press.filter(|_|empty);
            if let (Some(press),Some(presses))=(press,s.presses.get(&self.tab)){presses.give_back(press);}
            drop(s);
            if empty{self.close(source,target);}
            (self.registry.sink)(self.tab,self.epoch,FromContent::OpenTab(asked));
            return true;
        }
        // (Nothing happens, and the page is not told why.)
        if super::shows_data(&url){return BrowsingContexts::related(&s,source,target);}
        BrowsingContexts::navigate_locked(&mut s,source,target,url,replace,false,None)}
    fn focus(&self,source:u64,target:u64)->bool{
        let owner={let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source)||!BrowsingContexts::related(&s,source,target){return false;}let asker=s.records.get(&source).and_then(|r|r.owner).map(|(tab,_)|tab);let r=s.records.get_mut(&target).unwrap();r.focus_when_attached=true;r.focus_asked_by=asker;if r.focus_notified{return true;}let owner=r.owner.filter(|_|r.ready);r.focus_notified=owner.is_some();owner};
        if let Some((tab,epoch))=owner{(self.registry.sink)(tab,epoch,FromContent::FocusContext(target));}true
    }
    fn close(&self,source:u64,target:u64)->bool{
        let owner={let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source)||!BrowsingContexts::related(&s,source,target)||!s.records[&target].script_opened{return false;}
            BrowsingContexts::clear_unsent(&mut s,target);s.seeds.remove(&target);
            let r=s.records.get_mut(&target).unwrap();r.info.closed=true;if let Some(tx)=&r.route{let _=tx.send(Inbox::Ui(ToContent::Shutdown));}r.owner};
        if let Some((tab,epoch))=owner{(self.registry.sink)(tab,epoch,FromContent::CloseContext(target));}true
    }
    fn set_name(&self,source:u64,target:u64,name:String)->bool{
        let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source)||name.len()>MAX_NAME_BYTES||!BrowsingContexts::related(&s,source,target)||s.records[&source].info.origin_key!=s.records[&target].info.origin_key{return false;}s.records.get_mut(&target).unwrap().info.name=name;true
    }
    fn post_message(&self,source:u64,target:u64,data:String,target_origin_key:Option<String>)->bool{
        let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source)||data.len()>MAX_MESSAGE_BYTES||!BrowsingContexts::related(&s,source,target){return false;}
        let origin=s.records[&source].info.origin.clone();
        let bytes=data.len().saturating_add(origin.len()).saturating_add(target_origin_key.as_ref().map_or(0,String::len)).saturating_add(256);
        BrowsingContexts::enqueue(&mut s,target,bytes,None,None,|ticket|ToContent::ContextMessage{id:target,ticket,message:WindowMessage{source,data,origin,target_origin_key}})
    }
    fn disown(&self,source:u64){let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,source){return;}if let Some(r)=s.records.get_mut(&source){r.info.opener=None;}}
    fn document_changed(&self,id:u64,url:Url,origin:String,policy:WindowPolicy){
        let mut s=self.registry.state.lock().unwrap();if !self.valid(&s,id){return;}let Some(r)=s.records.get(&id)else{return};if r.info.closed{return;}
        let blank=url.is_blank_document();
        let key=if blank{r.info.origin_key.clone()}else if origin=="null"{self.registry.opaque(&mut s)}else{origin.clone()};
        let r=s.records.get_mut(&id).unwrap();r.info.url=url.clone();r.prepared=None;
        if !blank{r.info.file_origin=url.scheme=="file"&&origin=="null";r.info.origin=origin;r.info.origin_key=key;r.info.base_url=url;r.info.policy=policy;}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn url(value:&str)->Url{Url::parse_absolute(value).unwrap()}
    fn registry()->Arc<BrowsingContexts>{BrowsingContexts::new(Arc::new(|_,_,_|{}))}
    fn request(source:u64,origin:&str,name:&str)->WindowOpenRequest{WindowOpenRequest{source,source_origin:origin.into(),source_url:url(&format!("{origin}/page")),source_base_url:url(&format!("{origin}/base/")),url:None,name:name.into(),noopener:false,noreferrer:false,activated:false,policy:Default::default()}}
    /// `host`, just after the user pressed in tab 1.
    fn pressed<'a>(registry:&BrowsingContexts,host:&'a Arc<dyn WindowHost>)->&'a Arc<dyn WindowHost>{registry.presses(1).grant();host}
    fn parent(registry:&Arc<BrowsingContexts>)->WindowBinding{
        let binding=registry.reserve_tab(1,1);binding.context().host.document_changed(binding.id,url("https://one.example.test/page"),"https://one.example.test".into(),Default::default());binding
    }
    /// The page asks for the program itself: no window is made, and one it
    /// opened for that alone goes and gives its press back.
    #[test]
    fn a_link_to_another_program_opens_no_window(){
        let seen=Arc::new(Mutex::new(Vec::new()));let log=seen.clone();
        let registry=BrowsingContexts::new(Arc::new(move|tab,_,msg|log.lock().unwrap().push((tab,match msg{FromContent::OpenTab(r)=>r.url.to_string(),FromContent::OpenContext(_)=>"window".into(),other=>format!("{other:?}")}))));
        let page=parent(&registry);let host=page.context().host;let own="https://one.example.test";let presses=registry.presses(1);
        for name in ["","_blank","_self","mine"]{
            presses.grant();
            assert!(host.open(WindowOpenRequest{url:Some(url("someapp://x")),..request(page.id,own,name)}).is_none());
            assert_eq!(std::mem::take(&mut *seen.lock().unwrap()),[(1,"someapp://x".to_string())],"{name}");
            assert!(presses.take(LINK_ACTIVATION).is_some(),"left for the question");
        }
        presses.grant();let window=host.open(request(page.id,own,"")).unwrap();
        assert!(presses.last(LINK_ACTIVATION).is_none()&&registry.press_at(window).is_some());
        assert!(host.navigate(page.id,window,url("intent://x#Intent;scheme=someapp;end"),false));
        assert!(registry.info(window).unwrap().closed&&presses.take(LINK_ACTIVATION).is_some());
        assert_eq!(seen.lock().unwrap().last().unwrap(),&(1,"intent://x#Intent;scheme=someapp;end".to_string()));
        // Not for another origin than the page's, nor of any length.
        seen.lock().unwrap().clear();
        assert!(host.open(WindowOpenRequest{url:Some(url("someapp://x")),..request(page.id,"https://two.example.test","")}).is_none());
        assert!(host.open(WindowOpenRequest{url:Some(url(&format!("someapp:{}","x".repeat(MAX_URL_BYTES)))),..request(page.id,own,"")}).is_none());
        assert!(seen.lock().unwrap().is_empty());
    }
    #[test]
    fn a_press_heard_of_late_opens_one_window_of_its_page(){
        let registry=registry();let page=parent(&registry);let host=page.context().host;let presses=registry.presses(1);
        let own="https://one.example.test";
        let late=|seconds|{presses.grant();presses.age(std::time::Duration::from_secs(seconds));};
        let open=|activated|host.open(WindowOpenRequest{activated,..request(page.id,own,"")});
        late(10);assert!(open(false).is_none(),"the page heard of it long ago");
        late(10);assert!(!registry.front(open(true).unwrap()));assert!(open(true).is_none(),"two windows from one press");
        late(31);assert!(open(true).is_none(),"no longer than a link");
        // The same press for a link and a window, in both orders.
        late(10);assert!(presses.take(LINK_ACTIVATION).is_some()&&open(true).is_none());
        late(10);assert!(open(true).is_some()&&presses.take(LINK_ACTIVATION).is_none());
        // Another document is shown.
        late(10);presses.forget();assert!(open(true).is_none());
        // Not for another origin than the page's, which does not spend it either.
        late(10);assert!(host.open(WindowOpenRequest{activated:true,..request(page.id,"https://two.example.test","")}).is_none()&&presses.take(LINK_ACTIVATION).is_some());
        // The page's word alone is no press: blocked, and said.
        registry.take_blocked(1);assert!(open(true).is_none());assert_eq!(registry.take_blocked(1).count,1);
    }
    #[test]
    fn renderer_rebind_keeps_identity_and_atomically_revokes_old_capability(){
        let registry=registry();let binding=parent(&registry);let old=binding.context();
        let child=pressed(&registry,&old.host).open(request(old.id,"https://one.example.test","auth")).unwrap();
        let replacement=registry.reserve_tab(1,2);assert_eq!(replacement.id,binding.id);
        replacement.context().host.document_changed(binding.id,url("https://two.example.test/new"),"https://two.example.test".into(),Default::default());
        assert!(old.host.info(binding.id).is_none());assert!(pressed(&registry,&old.host).open(request(old.id,"https://one.example.test","late")).is_none());
        assert!(!old.host.navigate(old.id,child,url("https://one.example.test/stale"),false));assert!(!old.host.focus(old.id,child));assert!(!old.host.close(old.id,child));assert!(!old.host.set_name(old.id,child,"stale".into()));
        assert!(!old.host.post_message(old.id,child,"payload".into(),None));
        old.host.document_changed(old.id,url("https://one.example.test/stale"),"https://one.example.test".into(),Default::default());
        assert!(!registry.prepare_blank(old.id,1,1,1));
        registry.detach(old.id,1,1);assert_eq!(registry.info(old.id).unwrap().origin,"https://two.example.test");assert!(!registry.info(old.id).unwrap().closed);
    }
    #[test]
    fn commands_before_attachment_are_fifo_and_acknowledged_by_renderer_lease(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let child=pressed(&registry,&host).open(request(parent.id,"https://one.example.test","auth")).unwrap();
        assert!(host.navigate(parent.id,child,url("https://one.example.test/callback"),false));assert!(host.post_message(parent.id,child,"owned-clone".into(),None));
        let binding=registry.popup_binding(child,2,1).unwrap();let(tx,rx)=std::sync::mpsc::channel();registry.attach(child,2,1,tx,false);assert!(rx.try_recv().is_err());registry.ready(child,2,1);
        let first=match rx.recv().unwrap(){Inbox::Ui(ToContent::ContextNavigate{id,ticket,request,..})=>{assert_eq!(id,child);assert_eq!(request.url.path,"/callback");ticket},_=>panic!("navigation first")};
        let second=match rx.recv().unwrap(){Inbox::Ui(ToContent::ContextMessage{id,ticket,message})=>{assert_eq!(id,child);assert_eq!(message.origin,"https://one.example.test");assert_eq!(message.data,"owned-clone");ticket},_=>panic!("message second")};
        assert!(first<second);assert!(!registry.acknowledge(child,2,99,first));assert!(registry.acknowledge(child,2,1,first));assert!(registry.acknowledge(child,2,1,second));assert_eq!(registry.state.lock().unwrap().pending_bytes,0);
        drop(binding);
    }

    #[test]
    fn site_handoff_delivers_queued_messages_only_to_the_replacement_document() {
        let registry = registry();
        let parent = parent(&registry);
        let opener = parent.context().host;
        let target = url("https://other.test/callback");
        let mut open = request(parent.id, "https://one.example.test", "auth");
        open.url = Some(target.clone());
        let id = pressed(&registry,&opener).open(open).unwrap();
        assert!(opener.post_message(parent.id, id, "payload".into(), Some("https://other.test".into())));

        let old = registry.popup_binding(id, 2, 1).unwrap();
        old.ready(); // A live process can report its blank before attach.
        let (old_tx, old_rx) = std::sync::mpsc::channel();
        registry.attach(id, 2, 1, old_tx, true);
        let Inbox::Ui(command @ ToContent::ContextNavigate { ticket, .. }) = old_rx.try_recv().unwrap() else { panic!("initial navigation") };
        assert!(old_rx.try_recv().is_err());
        assert!(registry.claim_handoff(id, 2, 1, ticket));
        old.ready();
        assert!(old_rx.try_recv().is_err());

        let replacement = registry.reserve_tab(2, 2);
        assert_eq!(replacement.id, id);
        assert_eq!(registry.info(id).unwrap().opener, Some(parent.id));
        old.renderer_gone();
        let (tx, rx) = std::sync::mpsc::channel();
        registry.attach(id, 2, 2, tx, true);
        assert!(registry.send_handoff(id, 2, 2, command));
        let Inbox::ContextHandoff(ToContent::ContextNavigate { request, replace, .. }) = rx.try_recv().unwrap() else { panic!("replacement navigation") };
        assert_eq!(request.url, target);
        assert_eq!(*request.client(), Initiator::of(&url("https://one.example.test/")));
        assert_eq!(request.referer, Some(url("https://one.example.test/page")));
        assert!(!replace);
        assert!(!old.acknowledge(ticket));
        assert!(replacement.acknowledge(ticket));
        assert!(rx.try_recv().is_err());

        replacement.context().host.document_changed(id, target, "https://other.test".into(),Default::default());
        replacement.ready();
        let Inbox::Ui(ToContent::ContextMessage { ticket, message, .. }) = rx.try_recv().unwrap() else { panic!("queued message") };
        assert_eq!(message.source, parent.id);
        assert_eq!(message.origin, "https://one.example.test");
        assert_eq!(message.target_origin_key.as_deref(), Some("https://other.test"));
        assert_eq!(message.data, "payload");
        assert!(replacement.acknowledge(ticket));
        assert_eq!(registry.state.lock().unwrap().pending_bytes, 0);
    }
    #[test]
    fn a_command_for_a_shown_document_ends_when_its_window_goes_to_another_site(){
        for (site,leaves) in [("https://example.test",false),("https://other.test",true),(sites::INTERNAL,true),(sites::OPAQUE,true)]{
            let registry=registry();let page=registry.reserve_tab_in(1,1,Some("https://example.test"));let host=page.context().host;let own="https://one.example.test";
            host.document_changed(page.id,url("https://one.example.test/page"),own.into(),Default::default());
            let (tx,rx)=std::sync::mpsc::channel();registry.attach(page.id,1,1,tx,true);registry.ready(page.id,1,1);
            // The first is with the page; the others wait for its answer.
            assert!(host.post_message(page.id,page.id,"first".into(),None));
            assert!(host.navigate(page.id,page.id,url("javascript:void(0)"),false));
            assert!(host.post_message(page.id,page.id,"last".into(),None));
            assert!(matches!(rx.try_recv(),Ok(Inbox::Ui(ToContent::ContextMessage{..}))));assert!(rx.try_recv().is_err());

            let next=registry.reserve_tab_in(1,2,Some(site));page.renderer_gone();
            let (tx,rx)=std::sync::mpsc::channel();registry.attach(page.id,1,2,tx,true);
            let info=registry.info(page.id).unwrap();
            assert_eq!((info.origin.as_str(),info.origin_key.as_str())==(own,own),!leaves,"{site}");
            assert_eq!(info.url.is_blank_document()&&info.base_url.is_blank_document(),leaves,"{site}");
            next.context().host.document_changed(page.id,url("about:blank"),"null".into(),Default::default());next.ready();
            let came=match rx.try_recv(){Ok(Inbox::Ui(ToContent::ContextNavigate{..}))=>true,Err(_)=>false,Ok(_)=>panic!("another command")};
            assert_eq!(came,!leaves,"{site}");
            let state=registry.state.lock().unwrap();
            assert_eq!((state.pending_bytes==0,state.pending_commands),(leaves,if leaves{0}else{2}),"{site}");
        }
    }

    #[test]
    fn a_window_in_another_process_does_not_act_as_the_document_before(){
        let own="https://one.example.test";
        for handed_over in [false,true]{
            let registry=registry();let page=registry.reserve_tab_in(1,1,Some("https://example.test"));let host=page.context().host;
            host.document_changed(page.id,url("https://one.example.test/page?token=1"),own.into(),Default::default());
            let (to_page,messages)=std::sync::mpsc::channel();registry.attach(page.id,1,1,to_page,false);page.ready();
            let child=pressed(&registry,&host).open(request(page.id,own,"auth")).unwrap();
            let first=registry.popup_binding_in(child,2,1,Some("https://example.test")).unwrap();
            let (tx,rx)=std::sync::mpsc::channel();registry.attach(child,2,1,tx,true);first.ready();
            first.context().host.document_changed(child,url("https://one.example.test/child"),own.into(),Default::default());
            if handed_over{
                assert!(host.navigate(page.id,child,url("https://other.test/"),false));
                let Ok(Inbox::Ui(command))=rx.try_recv()else{panic!("the navigation")};
                assert!(registry.claim_handoff(child,2,1,BrowsingContexts::ticket_of(&command)));
            }
            let next=registry.reserve_tab_in(2,2,Some("https://other.test"));let its=next.context().host;
            let strange=||{
                assert!(!its.navigate(child,page.id,url("javascript:0"),false));
                assert!(!its.set_name(child,page.id,"named".into()));
                let seen=its.info(page.id).unwrap();assert_eq!((seen.origin.as_str(),seen.origin_key.as_str(),seen.url.to_string().as_str()),("null","","about:blank"));
                let itself=its.info(child).unwrap();assert_eq!((itself.origin.as_str(),itself.url.to_string().as_str(),itself.base_url.to_string().as_str(),itself.file_origin),("null","about:blank","about:blank",false));
                assert_eq!((itself.opener,itself.name.as_str()),(Some(page.id),"auth"));
                assert!(its.open(request(child,own,"")).is_none());
                assert!(its.post_message(child,page.id,"x".into(),None));
                let Ok(Inbox::Ui(ToContent::ContextMessage{message,..}))=messages.try_recv()else{panic!("the message")};
                assert_eq!(message.origin,"null");
            };
            strange();
            its.document_changed(child,url("about:blank"),own.into(),Default::default());
            strange();
            its.document_changed(child,url("https://other.test/"),"https://other.test".into(),Default::default());
            assert_eq!(registry.info(child).unwrap().origin,"https://other.test");
        }
    }

    #[test]
    fn a_message_for_a_document_still_to_come_waits_for_it_in_another_process(){
        let registry=registry();let opener=parent(&registry);let host=opener.context().host;
        let child=pressed(&registry,&host).open(request(opener.id,"https://one.example.test","auth")).unwrap();
        registry.popup_binding_in(child,2,1,Some("https://example.test")).unwrap();
        assert!(host.post_message(opener.id,child,"payload".into(),None));
        assert!(host.navigate(opener.id,child,url("javascript:void(0)"),false));
        let next=registry.reserve_tab_in(2,2,Some("https://other.test"));
        let (tx,rx)=std::sync::mpsc::channel();registry.attach(child,2,2,tx,true);
        next.context().host.document_changed(child,url("https://other.test/"),"https://other.test".into(),Default::default());next.ready();
        let Ok(Inbox::Ui(ToContent::ContextMessage{ticket,message,..}))=rx.try_recv()else{panic!("the message")};
        assert_eq!(message.data,"payload");assert!(next.acknowledge(ticket));
        assert!(rx.try_recv().is_err(),"a script address is for the document it was made for");
        assert_eq!(registry.state.lock().unwrap().pending_bytes,0);
    }

    #[test]
    fn a_message_leaves_the_browser_only_for_the_origin_it_is_addressed_to(){
        for site_routing in [false,true]{
            let registry=registry();let opener=parent(&registry);let host=opener.context().host;
            let child=pressed(&registry,&host).open(request(opener.id,"https://one.example.test","auth")).unwrap();
            let window=registry.popup_binding(child,2,1).unwrap();let its=window.context().host;
            let (tx,rx)=std::sync::mpsc::channel();registry.attach(child,2,1,tx,site_routing);
            let post=|data:&str,to:Option<&str>|assert!(host.post_message(opener.id,child,data.into(),to.map(str::to_string)));
            let (one,two)=("https://one.example.test","https://two.example.test");
            // While the document loads each waits for it.
            post("for one",Some(one));post("for two",Some(two));post("for any",None);
            assert!(rx.try_recv().is_err());assert_eq!(registry.state.lock().unwrap().pending_commands,3);
            its.document_changed(child,url("https://two.example.test/"),two.into(),Default::default());window.ready();
            post("late for one",Some(one));post("late for nobody",Some(""));post("late for two",Some(two));
            let mut came=Vec::new();
            while let Ok(Inbox::Ui(ToContent::ContextMessage{ticket,message,..}))=rx.try_recv(){came.push(message.data);assert!(window.acknowledge(ticket));}
            assert_eq!(came,["for two","for any","late for two"],"{site_routing}");
            let state=registry.state.lock().unwrap();
            assert_eq!((state.pending_bytes,state.pending_commands,state.records[&child].pending_bytes),(0,0,0),"{site_routing}");
        }
    }

    #[test]
    fn a_document_with_an_opaque_origin_is_addressed_by_its_own_key(){
        let registry=registry();let page=parent(&registry);let host=page.context().host;
        let (tx,rx)=std::sync::mpsc::channel();registry.attach(page.id,1,1,tx,false);page.ready();
        let to_self=|key:&str|{assert!(host.post_message(page.id,page.id,"x".into(),Some(key.into())));rx.try_recv().is_ok()};
        assert!(to_self("https://one.example.test"));
        host.document_changed(page.id,url("https://one.example.test/"),"null".into(),Default::default());
        let key=registry.info(page.id).unwrap().origin_key;
        assert!(to_self(&key));
        for other in ["null","https://one.example.test","opaque:9:9",""]{assert!(!to_self(other),"{other:?}");}
    }

    #[test]
    fn active_inbox_bytes_remain_charged_until_consumed_or_receiver_drops(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let(tx,rx)=std::sync::mpsc::channel();registry.attach(parent.id,1,1,tx,false);registry.ready(parent.id,1,1);
        let payload="x".repeat(1024*1024);let mut accepted=0;
        while host.post_message(parent.id,parent.id,payload.clone(),None){accepted+=1;assert!(accepted<MAX_PENDING);}
        assert!(accepted>0);let bytes=registry.state.lock().unwrap().pending_bytes;assert!(bytes<=MAX_CONTEXT_BYTES);
        registry.detach(parent.id,1,1);assert_eq!(registry.state.lock().unwrap().pending_bytes,bytes,"closing does not release bytes still held by a live receiver");
        drop(rx);registry.renderer_gone(parent.id,1,1);assert_eq!(registry.state.lock().unwrap().pending_bytes,0);
    }
    #[test]
    fn navigation_budget_includes_owned_referrer_metadata(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let huge=url(&format!("https://one.example.test/page?{}","x".repeat(MAX_CONTEXT_BYTES)));
        host.document_changed(parent.id,huge,"https://one.example.test".into(),Default::default());
        assert!(!host.navigate(parent.id,parent.id,url("https://one.example.test/small"),false));
        assert_eq!(registry.state.lock().unwrap().pending_bytes,0);
    }
    #[test]
    fn post_message_captures_send_origin_and_survives_sender_close(){
        let registry=registry();let parent=parent(&registry);let parent_host=parent.context().host;
        let child=pressed(&registry,&parent_host).open(request(parent.id,"https://one.example.test","auth")).unwrap();let child=registry.popup_binding(child,2,1).unwrap();let child_host=child.context().host;
        let(tx,rx)=std::sync::mpsc::channel();registry.attach(parent.id,1,1,tx,false);registry.ready(parent.id,1,1);
        assert!(child_host.post_message(child.id,parent.id,"callback".into(),Some("https://one.example.test".into())));
        child_host.document_changed(child.id,url("https://two.example.test/callback"),"https://two.example.test".into(),Default::default());assert!(child_host.close(child.id,child.id));
        match rx.recv().unwrap(){Inbox::Ui(ToContent::ContextMessage{message,..})=>{assert_eq!(message.origin,"https://one.example.test");assert_eq!(message.source,child.id);},_=>panic!("callback must survive close")};
        assert!(parent_host.info(child.id).unwrap().closed);
    }
    #[test]
    fn queued_javascript_cannot_cross_an_intervening_document_origin_change(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let child=pressed(&registry,&host).open(request(parent.id,"https://one.example.test","auth")).unwrap();let child=registry.popup_binding(child,2,1).unwrap();let(tx,rx)=std::sync::mpsc::channel();registry.attach(child.id,2,1,tx,false);registry.ready(child.id,2,1);
        assert!(host.navigate(parent.id,child.id,url("javascript:document.title='injected'"),false));
        let ticket=match rx.recv().unwrap(){Inbox::Ui(ToContent::ContextNavigate{javascript_origin:Some(_),ticket,..})=>ticket,_=>panic!("guarded JS navigation")};
        child.context().host.document_changed(child.id,url("https://two.example.test/"),"https://two.example.test".into(),Default::default());
        assert!(registry.acknowledge(child.id,2,1,ticket));
        assert!(!registry.allow_javascript(child.id,2,1,ticket));
    }
    #[test]
    fn a_window_of_another_origin_says_only_whether_it_is_closed_and_who_opened_it(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let child=pressed(&registry,&host).open(request(parent.id,"https://one.example.test","named")).unwrap();
        registry.popup_binding(child,2,1).unwrap().context().host.document_changed(child,url("https://two.example.test/secret?token=1"),"https://two.example.test".into(),Default::default());
        let stranger=registry.reserve_tab(9,1);
        let seen=host.info(child).unwrap();
        assert_eq!((seen.url.to_string(),seen.origin.as_str(),seen.origin_key.as_str(),seen.name.as_str()),("about:blank".to_string(),"null","",""));
        assert_eq!((seen.opener,seen.closed),(Some(parent.id),false));
        assert!(stranger.context().host.info(parent.id).is_none(),"an unrelated window");
        assert!(host.info(stranger.id).is_none());
        assert!(host.close(parent.id,child));
        assert!(host.info(child).unwrap().closed,"a closed window of the group stays readable");
        assert_eq!(host.info(parent.id).unwrap().url,url("https://one.example.test/page"));
    }
    #[test]
    fn about_with_no_path_is_the_blank_document(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let child=pressed(&registry,&host).open(request(parent.id,"https://one.example.test","empty")).unwrap();
        assert!(host.navigate(parent.id,child,url("about:"),false));
    }

    #[test]
    fn a_blank_document_comes_only_from_the_command_that_carried_it(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let child=pressed(&registry,&host).open(request(parent.id,"https://one.example.test","auth")).unwrap();let binding=registry.popup_binding(child,2,1).unwrap();
        let(tx,rx)=std::sync::mpsc::channel();registry.attach(child,2,1,tx,false);registry.ready(child,2,1);
        assert!(host.navigate(parent.id,child,url("about:blank"),false));
        let ticket=match rx.recv().unwrap(){Inbox::Ui(ToContent::ContextNavigate{ticket,..})=>ticket,_=>panic!("blank navigation")};
        // Not before the command is acknowledged, not for another ticket, once.
        assert!(!binding.prepare_blank(ticket));
        assert!(binding.acknowledge(ticket));
        assert!(!binding.prepare_blank(ticket+1));
        assert!(!binding.allow_javascript(ticket));
        assert!(binding.prepare_blank(ticket));
        assert!(!binding.prepare_blank(ticket));
        assert_eq!(registry.info(child).unwrap().origin,"https://one.example.test");
    }

    #[test]
    fn opaque_identities_and_noopener_are_not_familiar_named_targets(){
        let registry=registry();let source=registry.reserve_tab(1,1);let unrelated=registry.reserve_tab(2,1);
        let source_info=registry.info(source.id).unwrap();let other=registry.info(unrelated.id).unwrap();assert_eq!(source_info.origin,"null");assert_eq!(other.origin,"null");assert_ne!(source_info.origin_key,other.origin_key);
        let host=source.context().host;let make=|noopener|WindowOpenRequest{source:source.id,source_origin:"null".into(),source_url:url("about:blank"),source_base_url:url("https://one.example.test/base/"),url:None,name:"auth".into(),noopener,noreferrer:false,activated:false,policy:Default::default()};
        let child=pressed(&registry,&host).open(make(false)).unwrap();assert_eq!(pressed(&registry,&host).open(make(false)),Some(child));assert_eq!(registry.info(child).unwrap().origin_key,source_info.origin_key);
        let isolated=pressed(&registry,&host).open(make(true)).unwrap();assert_ne!(child,isolated);assert_eq!(registry.info(isolated).unwrap().opener,None);assert!(!host.navigate(source.id,isolated,url("https://one.example.test/"),false));
        assert!(!host.close(source.id,source.id),"normal user tabs are not script-closable");
    }
    #[test]
    fn a_new_tab_copies_the_openers_area_for_its_origin_only_with_an_opener(){
        let registry=registry();let parent=parent(&registry);let host=parent.context().host;
        let (own,other)=("https://one.example.test","https://two.example.test");
        let area=registry.session(1);
        area.lock().unwrap().set(own,"k",Some("v"));area.lock().unwrap().set(other,"k",Some("elsewhere"));
        let read=|tab:u64,origin:&str|registry.session(tab).lock().unwrap().get(origin,"k");
        let child=pressed(&registry,&host).open(request(parent.id,own,"named")).unwrap();
        area.lock().unwrap().set(own,"k",Some("later"));
        registry.popup_binding(child,2,1).unwrap();
        assert_eq!(read(2,own).as_deref(),Some("v"),"the copy is taken when the window is opened");
        assert_eq!(read(2,other),None,"only the opener's origin");
        registry.session(2).lock().unwrap().set(own,"k",Some("own"));
        assert_eq!(pressed(&registry,&host).open(request(parent.id,own,"named")),Some(child));
        assert_eq!(read(2,own).as_deref(),Some("own"),"reopening a named window copies nothing");
        assert_eq!(read(1,own).as_deref(),Some("later"));
        let alone=pressed(&registry,&host).open(WindowOpenRequest{noopener:true,..request(parent.id,own,"")}).unwrap();
        registry.popup_binding(alone,3,1).unwrap();
        assert_eq!(read(3,own),None);
        // A renderer cannot have another origin's area copied by claiming it.
        assert_eq!(pressed(&registry,&host).open(request(parent.id,other,"claimed")),None);
        registry.end_session(1);
        assert_eq!(read(1,own),None,"a closed tab's area is gone");
    }
    #[test]
    fn a_blank_window_takes_the_policy_of_the_document_that_opens_or_sends_it(){
        let registry=registry();let own="https://one.example.test";
        let policy=|csp:&[&str]|WindowPolicy{csp:csp.iter().map(|p|(p.to_string(),false)).collect(),sandboxed:false,referrer:Some(rabbithole_engine::net::ReferrerPolicy::Origin)};
        let page=parent(&registry);let host=page.context().host;
        host.document_changed(page.id,url("https://one.example.test/page"),own.into(),policy(&["img-src 'none'"]));
        // What it says when it opens the window only adds.
        for noopener in [false,true]{
            let child=pressed(&registry,&host).open(WindowOpenRequest{noopener,policy:policy(&["font-src 'none'"]),..request(page.id,own,"")}).unwrap();
            let info=registry.info(child).unwrap();
            assert_eq!(info.policy,policy(&["img-src 'none'","font-src 'none'"]),"noopener {noopener}");assert_eq!(info.origin,own);
            // Only the window itself hears of it.
            if !noopener{assert_eq!(host.info(child).unwrap().policy,WindowPolicy::default());}
            let binding=registry.popup_binding(child,2+noopener as u64,1).unwrap();let its=binding.context().host;
            assert_eq!(its.info(child).unwrap().policy.csp.len(),2);
            // A blank document says nothing new, whoever installs it.
            its.document_changed(child,url("about:blank"),own.into(),WindowPolicy::default());
            assert_eq!(registry.info(child).unwrap().policy.csp.len(),2);
            assert_eq!(registry.reserve_tab(2+noopener as u64,2).id,child);
            assert_eq!(registry.info(child).unwrap().policy.csp.len(),2,"in another process");
        }
        // Another document has its own, and a window sent back to a blank one has that of who sent it.
        let child=pressed(&registry,&host).open(request(page.id,own,"other")).unwrap();
        let binding=registry.popup_binding(child,9,1).unwrap();let its=binding.context().host;
        its.document_changed(child,url("https://two.example.test/"),"https://two.example.test".into(),policy(&["style-src 'none'"]));
        assert_eq!(registry.info(child).unwrap().policy,policy(&["style-src 'none'"]));
        let(tx,rx)=std::sync::mpsc::channel();registry.attach(child,9,1,tx,false);registry.ready(child,9,1);
        assert!(host.navigate(page.id,child,url("about:blank"),false));
        let Inbox::Ui(ToContent::ContextNavigate{ticket,..})=rx.recv().unwrap()else{panic!("a navigation")};
        assert!(registry.acknowledge(child,9,1,ticket)&&registry.prepare_blank(child,9,1,ticket));
        let info=registry.info(child).unwrap();
        assert_eq!((info.origin.as_str(),info.policy.csp.len()),(own,2));
    }
    #[test]
    fn a_window_opened_with_a_data_address_stays_blank(){
        let registry=registry();let page=parent(&registry);let host=page.context().host;let own="https://one.example.test";
        for (address,goes) in [("data:text/html,x",false),("data:,x",false),("data:image/svg+xml;base64,PHN2Zy8+",false),("data:application/octet-stream,x",true),("data:text/CSV;charset=utf-8,a%2Cb",true)]{
            let child=pressed(&registry,&host).open(WindowOpenRequest{url:Some(url(address)),..request(page.id,own,"")}).unwrap();
            let waiting=||registry.state.lock().unwrap().records[&child].queued.len();
            assert_eq!(waiting(),goes as usize,"{address}");
            assert!(host.navigate(page.id,child,url(address),false));
            assert_eq!(waiting(),2*goes as usize,"{address}");
        }
    }
    #[test]
    fn a_sandbox_goes_to_the_window_it_opens_unless_it_lets_it_out(){
        for (sandbox,kept) in [("sandbox allow-popups allow-scripts",true),("sandbox allow-popups allow-popups-to-escape-sandbox",false),("img-src 'none'",false)]{
            let registry=registry();let page=registry.reserve_tab(1,1);let host=page.context().host;
            let policy=WindowPolicy{csp:vec![(sandbox.into(),false)],..Default::default()};
            host.document_changed(page.id,url("https://one.example.test/"),"null".into(),policy.clone());
            let child=pressed(&registry,&host).open(request_from(page.id,"null")).unwrap();
            assert_eq!(registry.info(child).unwrap().policy,WindowPolicy{sandboxed:kept,..policy.clone()},"{sandbox}");
            assert_eq!(policy.for_navigation().sandboxed,sandbox.starts_with("sandbox"),"{sandbox}");
        }
    }
    fn request_from(source:u64,origin:&str)->WindowOpenRequest{WindowOpenRequest{source_origin:origin.into(),..request(source,"https://one.example.test","")}}
}

//! WebGL drawn by a GPU process. The application says how to reach it; a
//! thread it says nothing on draws in software.

use rabbithole_webgl::client::Client;
use std::cell::RefCell;
use std::sync::Arc;

/// Asked on the page's thread when a context is made: the connection to the GPU
/// process, or None for software.
pub type Connector = Box<dyn Fn() -> Option<Arc<Client>>>;

rabbithole_tls::thread_local! {
    static CONNECTOR: RefCell<Option<Connector>> = const { RefCell::new(None) };
}

/// For this thread only. Nothing set (every other platform, workers, private
/// windows): software.
pub fn set_connector(connector: Option<Connector>) {
    CONNECTOR.with(|c| *c.borrow_mut() = connector);
}

/// The connection for a context about to be made. It is not kept: the one after
/// a connection died is another.
pub(crate) fn connect() -> Option<Arc<Client>> {
    CONNECTOR.with(|c| c.borrow().as_ref().and_then(|connector| connector()))
}

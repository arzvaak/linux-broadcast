//! Observe registry and WirePlumber metadata once. Never poll the whole graph.
use crate::audio::SOURCE;
use broadcast_protocol::Device;
use pipewire::{
    link::{Link, LinkListener, LinkState},
    metadata::{Metadata, MetadataListener},
    registry::{Listener, RegistryRc},
    types::ObjectType,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};
#[derive(Default)]
pub struct Devices {
    links: BTreeMap<u32, (LinkListener, Link)>,
    active: Rc<RefCell<BTreeMap<u32, u32>>>,
    nodes: BTreeMap<u32, (bool, String, String)>,
    defaults: Rc<RefCell<Defaults>>,
    metadata: Option<(u32, MetadataListener, Metadata)>,
    override_previous: Option<Option<String>>,
}
#[derive(Default)]
struct Defaults {
    input: String,
    output: String,
    configured: Option<String>,
}
impl Devices {
    pub fn watch(reg: &RegistryRc, dev: &Rc<RefCell<Self>>) -> Listener {
        let weak = reg.downgrade();
        let add = dev.clone();
        let remove = dev.clone();
        let synthetic = std::env::var("LINUX_BROADCAST_TEST_INPUT").ok();
        reg.add_listener_local()
            .global(move |obj| {
                let Some(props) = obj.props else { return };
                let mut x = add.borrow_mut();
                match obj.type_ {
                    ObjectType::Link => {
                        let Some(reg) = weak.upgrade() else { return };
                        let Ok(link) = reg.bind::<Link, _>(obj) else {
                            return;
                        };
                        let active = x.active.clone();
                        let id = obj.id;
                        let listener = link
                            .add_listener_local()
                            .info(move |info| {
                                if matches!(info.state(), LinkState::Active) {
                                    active.borrow_mut().insert(id, info.output_node_id());
                                } else {
                                    active.borrow_mut().remove(&id);
                                }
                            })
                            .register();
                        x.links.insert(id, (listener, link));
                    }
                    ObjectType::Node => {
                        let Some(name) = props.get("node.name") else {
                            return;
                        };
                        let input = match props.get("media.class") {
                            Some("Audio/Source/Virtual") if synthetic.as_deref() == Some(name) => {
                                true
                            }
                            Some("Audio/Source")
                                if name != SOURCE
                                    && name != "linux_broadcast.source"
                                    && (synthetic.as_deref() == Some(name)
                                        || (!matches!(
                                            props.get("node.virtual"),
                                            Some("true" | "1")
                                        ) && name != "easyeffects_source")) =>
                            {
                                true
                            }
                            Some("Audio/Sink") => false,
                            _ => return,
                        };
                        let label = props
                            .get("node.description")
                            .or_else(|| props.get("node.nick"))
                            .unwrap_or(name);
                        x.nodes.insert(obj.id, (input, name.into(), label.into()));
                    }
                    ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                        let Some(reg) = weak.upgrade() else { return };
                        let Ok(meta) = reg.bind::<Metadata, _>(obj) else {
                            return;
                        };
                        let defs = x.defaults.clone();
                        let listener = meta
                            .add_listener_local()
                            .property(move |subject, key, _, value| {
                                if subject != 0 {
                                    return 0;
                                }
                                let name = value
                                    .and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok())
                                    .and_then(|v| v["name"].as_str().map(String::from));
                                let mut d = defs.borrow_mut();
                                match key {
                                    Some("default.audio.source") => {
                                        d.input = name.unwrap_or_default()
                                    }
                                    Some("default.audio.sink") => {
                                        d.output = name.unwrap_or_default()
                                    }
                                    Some("default.configured.audio.source") => d.configured = name,
                                    _ => {}
                                }
                                0
                            })
                            .register();
                        x.metadata = Some((obj.id, listener, meta));
                    }
                    _ => {}
                }
            })
            .global_remove(move |id| {
                let mut x = remove.borrow_mut();
                x.nodes.remove(&id);
                x.links.remove(&id);
                x.active.borrow_mut().remove(&id);
                if x.metadata.as_ref().is_some_and(|m| m.0 == id) {
                    x.metadata = None;
                }
            })
            .register()
    }
    // A grouped virtual source can stay Streaming after the last client leaves.
    pub fn recording(&self, id: u32) -> bool {
        self.active.borrow().values().any(|&source| source == id)
    }
    pub fn list(&self, input: bool) -> Vec<Device> {
        let d = self.defaults.borrow();
        let default = if input { &d.input } else { &d.output };
        self.nodes
            .values()
            .filter(|(i, _, _)| *i == input)
            .map(|(_, n, l)| Device {
                name: n.clone(),
                description: l.clone(),
                is_default: n == default,
            })
            .collect()
    }
    pub fn has(&self, input: bool, name: &str) -> bool {
        self.nodes
            .values()
            .any(|(i, n, _)| *i == input && n == name)
    }
    pub fn select_default(&mut self, select: bool) {
        let Some((_, _, meta)) = &self.metadata else {
            return;
        };
        let configured = self.defaults.borrow().configured.clone();
        let new = if select {
            if self.override_previous.is_some() {
                return;
            }
            self.override_previous = Some(configured);
            Some(SOURCE.into())
        } else {
            let Some(previous) = self.override_previous.take() else {
                return;
            };
            if configured.as_deref() != Some(SOURCE) {
                return;
            }
            previous
        };
        let value = new.map(|name| serde_json::json!({"name":name}).to_string());
        meta.set_property(
            0,
            "default.configured.audio.source",
            Some("Spa:String:JSON"),
            value.as_deref(),
        );
    }
}

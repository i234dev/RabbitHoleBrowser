//! One machine-readable memory report for a process: the allocator totals,
//! the OS view, each page's census and what the engine shares between pages
//! (fonts and caches). Opt-in diagnostics: nothing here runs unless asked,
//! and it walks every page's heap once. The agent's `debug {"memory":true}`
//! returns it.

use super::*;
use serde_json::{json, Value};

/// What the OS says about this process.
#[derive(Debug, Default, Clone)]
pub struct ProcessMemory {
    pub rss_kb: u64,
    /// Peak resident set (`VmHWM`).
    pub rss_peak_kb: u64,
    /// Linux `smaps_rollup` (0 elsewhere).
    pub pss_kb: u64,
    pub private_dirty_kb: u64,
    pub private_clean_kb: u64,
    pub anonymous_kb: u64,
    pub threads: u64,
}

fn kb_field(text: &str, key: &str) -> u64 {
    text.lines().find(|l| l.starts_with(key)).and_then(|l| l[key.len()..].trim().trim_end_matches("kB").trim().parse().ok()).unwrap_or(0)
}

impl ProcessMemory {
    pub fn read() -> ProcessMemory {
        let mut m = ProcessMemory::default();
        if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
            m.rss_kb = kb_field(&s, "VmRSS:");
            m.rss_peak_kb = kb_field(&s, "VmHWM:");
            m.threads = kb_field(&s, "Threads:");
        }
        if let Ok(s) = std::fs::read_to_string("/proc/self/smaps_rollup") {
            m.pss_kb = kb_field(&s, "Pss:");
            m.private_dirty_kb = kb_field(&s, "Private_Dirty:");
            m.private_clean_kb = kb_field(&s, "Private_Clean:");
            m.anonymous_kb = kb_field(&s, "Anonymous:");
        }
        m
    }
}

/// What the loader's shared caches hold.
#[derive(Debug, Default, Clone, Copy)]
pub struct CacheDetail {
    pub css_entries: usize,
    pub css_bytes: usize,
    pub font_entries: usize,
    pub font_bytes: usize,
    /// Of `font_bytes`: buffers no face holds (the rest is the faces' own
    /// SFNT data, shared by `Arc`).
    pub font_unshared_bytes: usize,
    pub integrity_entries: usize,
    pub integrity_bytes: usize,
    pub documents: usize,
    pub http_mem_entries: usize,
    pub http_mem_bytes: usize,
    pub image_entries: usize,
    pub image_bytes: usize,
    pub image_unreferenced_entries: usize,
    pub image_unreferenced_bytes: usize,
    /// Failed image fetches remembered (no pixels).
    pub image_failed_entries: usize,
}

impl Loader {
    pub fn cache_detail(&self) -> CacheDetail {
        let c = self.caches.lock().unwrap();
        let mut d = CacheDetail { css_entries: c.css.len(), css_bytes: c.css.values().map(|s| s.text.len()).sum(), ..Default::default() };
        d.font_entries = c.fonts.len();
        for f in c.fonts.values().flatten() {
            d.font_bytes += f.len();
            if Arc::strong_count(f) == 1 {
                d.font_unshared_bytes += f.len();
            }
        }
        d.integrity_entries = c.css.values().filter(|s| s.raw.is_some()).count();
        d.integrity_bytes = c.css.values().filter_map(|s| s.raw.as_ref()).map(|b| b.len()).sum();
        d.documents = c.documents.len();
        (d.image_entries, d.image_bytes, d.image_unreferenced_entries, d.image_unreferenced_bytes) = c.image_cache_stats();
        d.image_failed_entries = c.images.len() - d.image_entries;
        drop(c);
        let (hn, hb) = self.fetcher.net.cache.as_ref().map(|h| h.mem_stats()).unwrap_or((0, 0));
        d.http_mem_entries = hn;
        d.http_mem_bytes = hb;
        d
    }
}

fn js_json(label: &str, c: &rabbithole_script::js::heap::HeapCensus) -> Value {
    let shapes = c.shapes.shape_bytes + c.shapes.key_bytes + c.shapes.index_bytes + c.shapes.transition_bytes;
    let mut v = json!({
        "realm": label,
        "accounted_bytes": c.accounted(),
        "live_objects": c.table_len - c.free_slots,
        "slots": c.table_len,
        "slots_capacity": c.table_capacity,
        "live_slot_pct": c.live_slot_pct,
        // Capacity (what the allocator holds), then the length part of the slot table alone.
        "object_table_bytes": c.table_bytes + c.marks_bytes + c.side_bytes,
        "property_vector_bytes": c.shaped_values_bytes,
        "property_slack_bytes": (c.shaped_values_cap - c.shaped_values_len) * c.size_property,
        "shaped_objects": c.shaped_objects,
        "accessor_bytes": c.accessors.bytes,
        "dictionary_bytes": c.dict_bytes,
        "dictionary_objects": c.dict_objects,
        "elements_bytes": c.array_cap_bytes,
        "arrays": c.arrays,
        "string_bytes": c.string_bytes,
        "strings": c.strings,
        "string_duplicate_bytes": c.dup_bytes,
        "interned_table_bytes": c.intern_bytes,
        "shape_bytes": shapes,
        "shapes": c.shapes.shapes,
        "closure_bytes": c.closures.bytes,
        "closures": c.closures.count,
        "scope_bytes": c.scopes.bytes,
        "scopes": c.scopes.count,
        "native_function_bytes": c.natives.bytes,
        "host_wrapper_bytes": c.hosts.bytes,
        "hosts": c.hosts.count,
        "map_set_bytes": c.maps.bytes,
        "buffer_bytes": c.buffers.bytes,
        "other_payload_bytes": c.other_payload.bytes,
        "bytecode_bytes": c.code_bytes,
        "bytecode_functions": c.codes,
        "bytecode_source_bytes": c.code_source_bytes,
        "jit_code_bytes": c.jit_code_bytes,
        "bytecode_detail": code_detail(c),
        "kinds": c.kinds.iter().take(8).map(|(n, cb)| json!({"kind": n, "count": cb.count, "bytes": cb.bytes})).collect::<Vec<_>>(),
    });
    // `object_table_bytes` above is capacity; the length part is reported beside it.
    v["object_table_slots_bytes"] = json!(c.table_bytes);
    v["free_blocks"] = json!(c.free_blocks);
    v["object_table_len_bytes"] = json!(c.table_len_bytes);
    v
}

fn code_detail(c: &rabbithole_script::js::heap::HeapCensus) -> Value {
    let k = &c.code;
    let cb = |x: &rabbithole_script::js::heap::CB| json!([x.count, x.bytes]);
    let mut m = serde_json::Map::new();
    let mut put = |name: &str, v: Value| {
        m.insert(name.to_string(), v);
    };
    put("compiled", json!(k.compiled));
    put("stubs", json!(k.stubs));
    put("ops_bytes", json!(k.ops_bytes));
    put("positions_bytes", json!(k.positions_bytes));
    put("constants_bytes", json!(k.constants_bytes));
    put("ic_bytes", json!(k.ic_bytes));
    put("misc_bytes", json!(k.misc_bytes));
    put("stub_bytes", json!(k.stub_bytes));
    put("stub_spans", json!(k.stub_spans));
    put("reparses", json!(rabbithole_script::js::compiler::reparse_count()));
    put("stub_trees", json!(k.stub_trees));
    put("stub_tree_bytes", json!(k.stub_tree_bytes));
    put("scope_views", json!(k.scope_views));
    put("scope_view_bytes", json!(k.scope_view_bytes));
    put("sources", json!(k.sources));
    put("jitted", json!(k.jitted));
    put("jitted_bytes", json!(k.jitted_bytes));
    put("calls_zero", cb(&k.calls_zero));
    put("calls_one", cb(&k.calls_one));
    put("calls_2_9", cb(&k.calls_few));
    put("calls_10p", cb(&k.calls_many));
    put("age0", cb(&k.age0));
    put("age1", cb(&k.age1));
    put("age2_3", cb(&k.age2_3));
    put("age4p", cb(&k.age4p));
    put("flushable", cb(&k.flushable));
    Value::Object(m)
}

fn tab_json(label: &str, url: &str, c: &census::PageCensus) -> Value {
    let js_accounted: usize = c.js.iter().map(|(_, h)| h.accounted()).sum();
    json!({
        "tab": label,
        "url": url,
        "accounted_bytes": js_accounted + c.non_js_bytes(),
        "js_accounted_bytes": js_accounted,
        "js": c.js.iter().map(|(l, h)| js_json(l, h)).collect::<Vec<_>>(),
        "gc_pacing": c.gc.iter().map(|g| json!({
            "bytes_base": g[0], "bytes_budget": g[1], "object_threshold": g[2], "collections_started": g[3],
            "due_by_objects": g[4], "due_by_bytes": g[5], "due_by_bytes_only": g[6], "due_by_external": g[7], "idle_or_explicit": g[8]})).collect::<Vec<_>>(),
        "dom": {"nodes": c.dom_nodes, "bytes": c.dom_bytes, "text_bytes": c.dom_text_bytes, "attr_bytes": c.dom_attr_bytes},
        "style": {"computed_styles": c.styles, "bytes": c.style_bytes,
                  "sheets": c.sheets, "rules": c.sheet_rules, "selectors": c.sheet_selectors, "declarations": c.sheet_declarations, "tokens": c.sheet_tokens, "sheet_bytes_estimate": c.sheet_bytes,
                  "index_rules": c.index_rules, "index_bytes": c.index_bytes, "index_shared_bytes": c.index_shared_bytes},
        "scripts": {"count": c.scripts, "source_bytes": c.script_source_bytes},
        "layout": {"boxes": c.layout_boxes, "bytes": c.layout_bytes, "inline_items": c.layout_items, "lines": c.layout_lines},
        "display_list": {"items": c.display_items, "bytes": c.display_bytes, "hit_bytes": c.display_hit_bytes},
        "images": {"count": c.memory.images, "pixel_bytes": c.memory.image_bytes, "animation_frame_bytes": c.memory.anim_bytes,
                   "detached_source_bytes": c.memory.detached_image_bytes,
                   "background_images": c.background_images, "background_image_bytes": c.background_image_bytes},
        "sizes": {"css_rule": std::mem::size_of::<rabbithole_css::Rule>(), "css_style_rule": std::mem::size_of::<rabbithole_css::StyleRule>(), "css_selector": std::mem::size_of::<rabbithole_css::Selector>(), "css_compound": std::mem::size_of::<rabbithole_css::selector::Compound>(), "css_pseudo": std::mem::size_of::<rabbithole_css::selector::Pseudo>(), "css_attr_selector": std::mem::size_of::<rabbithole_css::selector::AttrSelector>(), "css_declaration": std::mem::size_of::<rabbithole_css::Declaration>(), "css_token": std::mem::size_of::<rabbithole_css::Token>(), "dom_node": c.size_dom_node, "computed_style": c.size_computed_style, "layout_box": c.size_layout_box, "display_item": c.size_display_item},
    })
}

fn fonts_json(f: &rabbithole_gfx::FontMemory) -> Value {
    let kind = |k: &rabbithole_gfx::FaceKindMemory| json!({"faces": k.faces, "parsed": k.parsed, "full_raster_fonts": k.raster_faces, "sfnt_bytes": k.sfnt_bytes, "fontdue_bytes_estimate": k.fontdue_estimate});
    let fontdue = f.bundled.fontdue_estimate + f.web.fontdue_estimate + f.system.fontdue_estimate;
    json!({
        "face_slots": f.slots,
        "bundled": kind(&f.bundled),
        "web": kind(&f.web),
        "system_path": kind(&f.system),
        "distinct_sfnt_buffers": f.distinct_sfnt_buffers,
        "distinct_sfnt_bytes": f.distinct_sfnt_bytes,
        "sfnt_holder_bytes_if_unshared": f.sfnt_holder_bytes,
        "max_holders_of_one_buffer": f.max_holders,
        "web_sfnt_charged_bytes": f.web_sfnt_charged,
        "mapped_files": f.mapped_files,
        "mapped_bytes": f.mapped_bytes,
        "fontdue_bytes_estimate": fontdue,
        "glyph_bitmap_cache": {"entries": f.glyph_count, "bytes": f.glyph_bytes},
        "shaping_cache": {"runs": f.shaping_runs, "bytes_estimate": f.shaping_run_bytes, "data_entries": f.shaping_data_entries, "shaper_faces": f.shaper_faces, "plans": f.shape_plans},
        "color_glyph_cache": {"entries": f.color_glyph_count, "bytes": f.color_glyph_bytes},
        "hint_faces": f.hint_faces,
        "fallback_cache_entries": f.fallback_entries,
        "accounted_bytes": f.distinct_sfnt_bytes + fontdue + f.glyph_bytes + f.shaping_run_bytes + f.color_glyph_bytes,
    })
}

impl Engine {
    /// The report. Each tab is `(label, page)`. With `gc`, every page's script
    /// heap is collected in full first, so the numbers are what stays alive.
    pub fn memory_json(&self, tabs: &mut [(String, &mut Page)], gc: bool) -> Value {
        if gc {
            for (_, p) in tabs.iter_mut() {
                p.collect_garbage();
            }
            rabbithole_script::js::trim_thread_caches();
        }
        let mut tab_values = Vec::new();
        let mut tab_accounted = 0usize;
        let mut js_objects = 0usize;
        let mut js_slots = 0usize;
        for (label, p) in tabs.iter_mut() {
            let url = p.url.to_string();
            let c = p.memory_census();
            tab_accounted += c.js.iter().map(|(_, h)| h.accounted()).sum::<usize>() + c.non_js_bytes();
            js_objects += c.memory.js_live_objects;
            js_slots += c.memory.js_slots;
            tab_values.push(tab_json(label, &url, &c));
        }
        let fonts = self.fonts.memory_detail();
        let caches = self.loader.cache_detail();
        let mse = rabbithole_script::media_mse::buffered_bytes();
        let video_queued = rabbithole_script::perf::queued_frame_bytes();
        let fonts_acc = fonts.distinct_sfnt_bytes + fonts.bundled.fontdue_estimate + fonts.web.fontdue_estimate + fonts.system.fontdue_estimate + fonts.glyph_bytes + fonts.shaping_run_bytes + fonts.color_glyph_bytes;
        // Cached images a page holds are in that page's census already.
        let caches_acc = caches.css_bytes + caches.font_unshared_bytes + caches.integrity_bytes + caches.http_mem_bytes + caches.image_unreferenced_bytes;
        let shared_acc = fonts_acc + caches_acc + mse + video_queued;
        let process = ProcessMemory::read();
        let live = rabbithole_script::js::alloc::process_bytes_in_use().max(0) as usize;
        let accounted = tab_accounted + shared_acc;
        json!({
            "process": {
                "rss_kb": process.rss_kb, "rss_peak_kb": process.rss_peak_kb, "pss_kb": process.pss_kb,
                "private_dirty_kb": process.private_dirty_kb, "private_clean_kb": process.private_clean_kb, "anonymous_kb": process.anonymous_kb,
                "threads": process.threads,
                "allocator_live_bytes": live,
                "thread_net_bytes": rabbithole_script::js::alloc::thread_bytes_in_use(),
                "pool_return": {"rounds": rabbithole_script::js::alloc::pool_return_rounds(), "reclaimed_chunks": rabbithole_script::js::alloc::reclaimed_chunks(), "decommitted_bytes": rabbithole_script::js::alloc::decommitted_bytes()},
                "mse_buffered_bytes": mse,
                "video_queued_frame_bytes": video_queued,
                "js_live_objects": js_objects, "js_slots": js_slots,
                // Tables of heaps parked for teardown (counted by no realm's census).
                "teardown_table_bytes": rabbithole_script::js::heap::teardown_table_bytes().0,
                "teardown_heaps": rabbithole_script::js::heap::teardown_table_bytes().1,
            },
            "tabs": tab_values,
            "shared": {
                "fonts": fonts_json(&fonts),
                "caches": {
                    "css": {"entries": caches.css_entries, "bytes": caches.css_bytes},
                    "web_fonts": {"entries": caches.font_entries, "bytes": caches.font_bytes, "unshared_bytes": caches.font_unshared_bytes},
                    "css_integrity": {"entries": caches.integrity_entries, "bytes": caches.integrity_bytes},
                    "documents": caches.documents,
                    "http_memory": {"entries": caches.http_mem_entries, "bytes": caches.http_mem_bytes},
                    "image_cache": {"entries": caches.image_entries, "bytes": caches.image_bytes, "unreferenced_entries": caches.image_unreferenced_entries, "unreferenced_bytes": caches.image_unreferenced_bytes, "failed_entries": caches.image_failed_entries},
                },
            },
            "totals": {
                "tabs_accounted_bytes": tab_accounted,
                "shared_accounted_bytes": shared_acc,
                "accounted_bytes": accounted,
                "allocator_live_bytes": live,
                "unaccounted_bytes": live as i64 - accounted as i64,
            },
        })
    }
}

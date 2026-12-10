//! Artwork loading: small disk cache + bounded in-memory texture cache.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

const MEM_CAP: usize = 400;

thread_local! {
    static CACHE: RefCell<HashMap<String, gdk::Texture>> = RefCell::new(HashMap::new());
}

fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("amlite").join("art")
}

fn disk_path(url: &str) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    cache_dir().join(format!("{:016x}.img", h.finish()))
}

fn fetch(url: &str) -> Option<Vec<u8>> {
    let p = disk_path(url);
    if let Ok(b) = std::fs::read(&p) {
        return Some(b);
    }
    let mut resp = ureq::get(url).header("User-Agent", "amlite").call().ok()?;
    let bytes = resp.body_mut().read_to_vec().ok()?;
    let _ = std::fs::create_dir_all(cache_dir());
    let _ = std::fs::write(&p, &bytes);
    Some(bytes)
}

/// Load `url` into `pic` asynchronously. If the picture is reused for another URL before
/// the load finishes, the stale result is dropped.
pub fn load(pic: &gtk::Image, url: &str) {
    load_into(pic.upcast_ref(), url, |w, t| {
        let img = w.downcast_ref::<gtk::Image>().expect("image");
        match t {
            Some(t) => img.set_paintable(Some(t)),
            None => {
                img.set_paintable(None::<&gdk::Paintable>);
                img.set_icon_name(Some("audio-x-generic-symbolic"));
            }
        }
    });
}

/// Like [`load`], for a `gtk::Picture` (cards: the picture's content-fit decides cropping).
/// No artwork leaves the picture empty; the card's CSS background shows instead.
pub fn load_picture(pic: &gtk::Picture, url: &str) {
    load_into(pic.upcast_ref(), url, |w, t| {
        w.downcast_ref::<gtk::Picture>().expect("picture").set_paintable(t);
    });
}

fn load_into(w: &gtk::Widget, url: &str, set: fn(&gtk::Widget, Option<&gdk::Texture>)) {
    w.set_widget_name(url);
    if url.is_empty() {
        set(w, None);
        return;
    }
    if let Some(t) = CACHE.with(|c| c.borrow().get(url).cloned()) {
        set(w, Some(&t));
        return;
    }
    set(w, None);
    let weak = w.downgrade();
    let url = url.to_string();
    glib::spawn_future_local(async move {
        let u = url.clone();
        let Ok(Some(bytes)) = gio::spawn_blocking(move || fetch(&u)).await else { return };
        let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) else { return };
        CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.len() >= MEM_CAP {
                c.clear();
            }
            c.insert(url.clone(), tex.clone());
        });
        if let Some(w) = weak.upgrade()
            && w.widget_name() == url.as_str() {
                set(&w, Some(&tex));
            }
    });
}

/// The texture for `url` (memory cache, disk cache or network), or None.
pub async fn texture(url: &str) -> Option<gdk::Texture> {
    if url.is_empty() {
        return None;
    }
    if let Some(t) = CACHE.with(|c| c.borrow().get(url).cloned()) {
        return Some(t);
    }
    let u = url.to_string();
    let bytes = gio::spawn_blocking(move || fetch(&u)).await.ok().flatten()?;
    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
}

/// Fill an artwork template (`{w}x{h}`) at a square size.
pub fn sized(template: &str, size: u32) -> String {
    template
        .replace("{w}", &size.to_string())
        .replace("{h}", &size.to_string())
        .replace("{f}", "jpg")
}

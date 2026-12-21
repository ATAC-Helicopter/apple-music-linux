use std::collections::VecDeque;
use std::sync::Arc;

use gpui::{App, AppContext, Entity, ImageCache, ImageCacheError, ImageCacheItem, RenderImage, Resource, Window};

/// Keep recent motion frames and their look-ahead frames without retaining an entire loop
/// in RAM. The JPEGs remain in the disk cache. At 300×400 RGBA this is about 30 MiB of pixels.
const FRAMES: usize = 64;

#[derive(Default)]
pub(super) struct MotionCache(VecDeque<(Resource, ImageCacheItem)>);

impl MotionCache {
    pub(super) fn new(cx: &mut App) -> Entity<Self> {
        let cache = cx.new(|_| Self::default());
        cx.observe_release(&cache, |cache, cx| {
            for (_, entry) in cache.0.drain(..) {
                if let Some(Ok(image)) = entry.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        cache
    }
}

impl ImageCache for MotionCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let entry = if let Some(index) = self.0.iter().position(|(key, _)| key == resource) {
            self.0.remove(index).expect("cache index just found")
        } else {
            if self.0.len() == FRAMES
                && let Some((_, entry)) = self.0.pop_front()
                && let Some(Ok(image)) = entry.get()
            {
                cx.drop_image(image, Some(window));
            }
            (resource.clone(), ImageCacheItem::new(resource, cx))
        };
        let result = entry.1.use_image(window);
        self.0.push_back(entry);
        result
    }
}

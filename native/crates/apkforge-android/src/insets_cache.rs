//! Android can report zero insets before the first window layout. Sample
//! again after attachment and focus changes, then let the renderer sleep.
use std::time::Duration;

#[derive(Default)]
pub(crate) struct InsetsCache {
    screen: Option<([f32; 3], bool)>,
    points: [f32; 4],
    reads: usize,
    next: Option<f64>,
}

impl InsetsCache {
    pub(crate) fn update(
        &mut self,
        geometry: [f32; 3],
        focused: bool,
        now: f64,
        sample: impl FnOnce() -> Option<[i32; 4]>,
    ) -> ([f32; 4], Option<Duration>) {
        let screen = (geometry, focused);
        if self.screen != Some(screen) {
            self.screen = Some(screen);
            self.reads = 0;
            self.next = Some(now);
        }
        if self.next.is_some_and(|t| now >= t) {
            self.next = None;
            if let Some(px) = sample() {
                let [width, height, scale] = geometry;
                self.points = px.map(|p| p.max(0) as f32 / scale);
                // Protect the gesture handle while Android is still measuring
                // bars. A landscape device can have a navigation bar on a side.
                if self.points[3] == 0. && width <= height {
                    self.points[3] = 24.;
                }
                if focused && let Some(delay) = [0.25, 0.75, 1.5].get(self.reads) {
                    self.next = Some(now + delay);
                }
                self.reads += 1;
            } else {
                // Older Android versions already exclude the bars.
                self.points = [0.; 4];
            }
        }
        (
            self.points,
            self.next
                .map(|t| Duration::from_secs_f64((t - now).max(0.))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: [f32; 3] = [360., 720., 2.];

    #[test]
    fn cold_start_recovers_without_a_resize_or_an_idle_poll() {
        let mut cache = InsetsCache::default();
        let first = cache.update(SCREEN, true, 0., || Some([0, 48, 0, 0]));
        assert_eq!(
            first,
            ([0., 24., 0., 24.], Some(Duration::from_millis(250)))
        );
        assert_eq!(cache.update(SCREEN, true, 0.1, || panic!()).0, first.0);
        let settled = || Some([0, 48, 0, 64]);
        assert_eq!(cache.update(SCREEN, true, 0.3, settled).0[3], 32.);
        cache.update(SCREEN, true, 1.1, settled);
        assert_eq!(cache.update(SCREEN, true, 3., settled).1, None);
        assert_eq!(cache.update(SCREEN, true, 60., || panic!()).0[3], 32.);
    }

    #[test]
    fn rereads_on_focus_rotation_and_density_changes() {
        let mut cache = InsetsCache::default();
        let bars = || Some([0, 48, 0, 72]);
        cache.update(SCREEN, true, 0., bars);
        assert_eq!(cache.update(SCREEN, false, 0.01, bars).1, None);
        assert_eq!(
            cache.update(SCREEN, true, 0.02, || Some([0, 48, 0, 96])).0[3],
            48.
        );
        let side = || Some([60, 48, 84, 0]);
        let landscape = cache.update([720., 360., 2.], true, 0.03, side);
        assert_eq!(landscape.0, [30., 24., 42., 0.]);
        assert_eq!(
            cache.update([720., 360., 3.], true, 0.04, side).0,
            [20., 16., 28., 0.]
        );
    }

    #[test]
    fn pre_edge_to_edge_windows_keep_the_whole_surface() {
        let mut cache = InsetsCache::default();
        assert_eq!(cache.update(SCREEN, true, 0., || None), ([0.; 4], None));
        assert_eq!(cache.update(SCREEN, true, 0.5, || panic!()).1, None);
    }
}

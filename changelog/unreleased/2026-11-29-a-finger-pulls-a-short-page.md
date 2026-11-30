- **A finger still pulls a page too short to scroll.** Since the wheel, touch drags and Page
  Up/Down pass over a viewport with nothing to scroll (#1021), a finger on a page whose content
  fits, with no viewport around it that has room, moved nothing: no rubber band past the top and
  no spring back, so an app's pull-to-refresh on a short page, or a sheet that follows its rows
  down, never heard the pull. A touch now holds the innermost such viewport as a last resort
  (`RuntimeCore::scroll_band_at`), as iOS and Chromium on Android do; a viewport with room still
  takes the finger first.

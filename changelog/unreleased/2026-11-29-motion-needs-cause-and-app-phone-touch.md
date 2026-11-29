- **`Runtime::set_motion_needs_cause` and `App::phone_touch`.** An embedder's headless rig can
  give a bare `Runtime` the rule every app window has (a commit no input caused mounts and
  unmounts at once) with `set_motion_needs_cause(true)`, and read it back with
  `motion_needs_cause()`. `App::phone_touch(bool)` turns `Runtime::set_phone_touch` on or off for
  the app's windows; unset, each host keeps its own default.

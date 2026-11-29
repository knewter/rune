- **A finger on a sideways viewport inside a vertical one scrolls the one it means.** The
  viewport is picked from the finger's whole travel to the touch slop: a wide code block or
  table (`El::scroll_x`) in a chat takes the finger only once it has gone twice as far across
  as along, as Chromium's scroll rails and Android's `ViewPager` decide, so a diagonal scrolls
  the chat. One at its end the way the finger drags it passes the finger on, to a viewport around
  it that can still move that way or to an element's swipe (`El::on_swipe`), and only rubber-bands
  when nothing else takes it. An element's swipe over a vertical viewport waits for the same
  proportion. The pan and its fling stay with the viewport the finger picked.

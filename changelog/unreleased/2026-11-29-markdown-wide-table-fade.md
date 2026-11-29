- **A Markdown table wider than the text fades its sides as a wide code block does.** Under
  `Markdown::scroll_wide`, both of a table's sideways viewports (at its natural width, and sized
  to a known `MarkdownStyle::text_width` with its rounded clip) take `MarkdownStyle::wide_fade`
  (12 points by default; 0 keeps the hard edge they had).

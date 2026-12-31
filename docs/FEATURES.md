# Quire feature parity with the PdfCraft desktop app

This table compares every command in PdfCraft's command registry (`pdfcraft-commands.txt`, 232 entries) with the corresponding Quire command. Status values are `done`, `partial`, and `not supported by engine`. When no engine or UI support exists the reason is recorded here; the intentionally omitted help/branding links never exist as Quire commands.

Quire identifies actions as Ripplet `Command`s: every row marked `done` or `partial` is reachable from the command palette (unless hidden for automation), and all user-facing rows have menu entries. Commands taking arguments are automation-friendly: `quire FILE --run <id> '{...}'`.

| PdfCraft command | Label | Quire command id | Status | Notes / reason |
|---|---|---|---|---|
| `view.select_tool` | Select | `view.select-tool` | done | Select and text-selection tool. |
| `view.hand_tool` | Hand | `view.hand-tool` | done | Pan tool. |
| `file.open` | Open… | `file.open` | done | Open dialog or path argument; password prompt. |
| `file.open_recent` | Open Recent | `file.recent` | done | Opens a recent file by index; File menu lists recents. |
| `file.clear_recent` | Clear Recent Files | `file.clear-recent` | done | Clears the recents list. |
| `file.pin_folder` | Pin folder to Home… | `file.pin_folder` | partial | Pins folders to the Home screen; no folder browser in the open dialog. |
| `create.blank` | New blank PDF | `create.blank` | done | New blank PDF. |
| `measure.distance` | Measure distance | `measure.distance` | done | Distance measurement tool and automation. |
| `measure.perimeter` | Measure perimeter | `measure.perimeter` | done | Perimeter measurement tool and automation. |
| `measure.area` | Measure area | `measure.area` | done | Area measurement tool and automation. |
| `measure.scale` | Set measurement scale | `measure.scale` | done | Read/add drawing scale viewports. |
| `measure.info` | Measurement information | `measure.info` | done | Saved measurements listing and live readings. |
| `measure.snap` | Measurement snapping | `measure.snap` | done | Content snapping (endpoints, midpoints, intersections, paths). |
| `measure.export` | Export measurements as CSV | `measure.export` | done | Spreadsheet-safe CSV export. |
| `page.copy` | Copy pages | `page.copy` | done | Copies selected pages to the app page clipboard. |
| `page.cut` | Cut pages | `page.cut` | done | Copies pages to the page clipboard and deletes them. |
| `page.paste` | Paste pages | `page.paste` | done | Inserts page clipboard pages after the selection. |
| `create.file` | Create PDF from file… | `create.file` | done | Convert file (PDF, image, text, office) with progress/cancel. |
| `create.multiple` | Create PDF from multiple files… | `create.multiple` | done | Combine source files into a new PDF. |
| `create.multiple_separate` | Create separate PDFs… | `create.multiple_separate` | done | Convert each file to its own PDF. |
| `create.images` | Create PDF from images… | `create.images` | done | Create a PDF from images. |
| `create.clipboard` | Create PDF from clipboard | `create.clipboard` | done | Create a PDF from clipboard text (or automation text). |
| `page.combine` | Combine files… | `file.combine` | done | Combines PDF files with a bookmark per file. |
| `file.save` | Save | `file.save` | done | Appends edits to the original file. |
| `file.save_as` | Save as… | `file.save-as` | done | Saves a copy under a new path. |
| `file.close` | Close file | `file.close` | done | Closes the active tab, prompting for unsaved changes. |
| `file.close_all` | Close all | `file.close-all` | done | Closes every tab, prompting for each dirty document. |
| `file.revert` | Revert | `file.revert` | done | Engine Session::revert with a confirmation modal. |
| `print.dialog` | Print… | `file.print` | partial | Printer, pages, copies, both sides, black and white, fit or actual size; writes a print-ready PDF too. No preview, booklets or driver options. |
| `file.properties` | Document properties… | `document.properties` | done | Tabbed Description/Fonts/Advanced/Security properties. |
| `file.word_count` | Word count… | `file.word_count` | done | Engine word counter off the UI thread with progress/cancel; JSON result and toast summary. |
| `edit.find` | Find… | `find.show` | done | Find bar. |
| `edit.replace` | Replace… | `edit.replace` | done | Engine paragraph-aware replace, off the UI thread with progress/cancel. |
| `edit.advanced_search` | Advanced search… | `edit.advanced_search` | done | Folder PDF search off the UI thread with progress/cancel. |
| `view.palette` | Find tools and commands… | `palette.open` | done | Ripplet command palette (mod-shift-p). |
| `view.layout.single` | Single page | `view.single-page` | done | Single-page view. |
| `view.layout.two_up` | Two-page view | `view.two-up` | done | Facing-page view. |
| `view.continuous` | Continuous scrolling | `view.continuous` | done | Continuous scrolling. |
| `view.page_gaps` | Show gaps between pages | `view.page_gaps` | done | Toggles the vertical gap between pages; persisted. |
| `view.layout.cover` | Show cover page in two-page view | `view.two-up-cover` | done | Cover page alone on the right. |
| `view.fit_width_scrolling` | Fit to width scrolling | `view.fit_width_scrolling` | done | One page across, fit width, continuous. |
| `view.fit_one_page` | Fit one full page | `view.fit_one_page` | done | Single page fitted whole. |
| `view.fit_visible` | Fit visible | `view.fit_visible` | done | Fits the non-white ink bounds rendered from the current page. |
| `view.marquee_zoom` | Marquee zoom | `view.marquee_zoom` | done | Drag a rectangle on the page to zoom into it. |
| `view.zoom.in` | Zoom in | `view.zoom-in` | done | Zoom in one step. |
| `view.zoom.out` | Zoom out | `view.zoom-out` | done | Zoom out one step. |
| `view.zoom.page_level` | Zoom to page level | `view.fit-page` | done | Equivalent to Fit Page. |
| `view.zoom.actual_size` | Actual size | `view.actual-size` | done | 100% zoom. |
| `view.zoom.fit_width` | Fit to width | `view.fit-width` | done | Fit to width. |
| `view.rotate.cw` | Rotate view clockwise | `view.rotate-cw` | done | View-only clockwise quarter turn. |
| `view.rotate.ccw` | Rotate view counterclockwise | `view.rotate-ccw` | done | View-only counterclockwise quarter turn. |
| `view.first_page` | First page | `go.first-page` | done | First page. |
| `view.last_page` | Last page | `go.last-page` | done | Last page. |
| `view.next_page` | Next page | `go.next-page` | done | Next page/spread. |
| `view.previous_page` | Previous page | `go.previous-page` | done | Previous page/spread. |
| `edit.copy` | Copy | `edit.copy` | done | Copies selected text. |
| `comment.copy` | Copy comments | `comment.copy` | partial | Copies one selected or named comment/thread as XFDF; multi-selection clipboard is not supported. |
| `comment.paste` | Paste comments | `comment.paste` | done | Pastes copied XFDF comments onto a page as new annotations. |
| `edit.column_select` | Column select | `edit.column_select` | done | Rectangular column selection tool. |
| `edit.snapshot` | Take a snapshot | `edit.snapshot` | done | Drag a rectangle to copy as PNG. |
| `view.full_screen` | Full screen mode | `view.full-screen` | done | Window full screen (F11). |
| `view.read_mode` | Read mode | `view.read-mode` | done | Hides chrome and sidebar; Esc exits. |
| `view.split` | Split | `—` | not supported by engine | The engine has no view/pane model and Quire paints one page view per tab; tabs provide multiple documents. |
| `view.next_tab` | Next tab | `view.next_tab` | done | Cycles open document tabs. |
| `view.previous_tab` | Previous tab | `view.previous_tab` | done | Cycles open document tabs backwards. |
| `view.previous_view` | Previous view | `view.previous_view` | partial | Page/scroll/zoom history for explicit page navigation; continuous pan/zoom is not recorded. |
| `view.next_view` | Next view | `view.next_view` | partial | Forward counterpart of view.previous_view. |
| `view.focus_page_input` | Go to page… | `view.focus_page_input` | done | Opens the Go to Page prompt (or takes a page argument under automation). |
| `view.rulers` | Rulers | `view.rulers` | partial | Simple tick-mark rulers along the top and left edges; no numeric labels. |
| `ui.dock.reset` | Reset side panels | `ui.dock.reset` | done | Resets the sidebar panel and its width; there is no floating dock layout. |
| `view.theme` | Switch light / dark theme | `view.toggle-theme` | done | Toggles light/dark theme. |
| `view.theme.system` | Use system setting | `view.theme.system` | done | Follows the window appearance captured at startup. |
| `view.theme.light` | Light gray | `view.theme.light` | done | Light interface theme. |
| `view.theme.dark` | Dark gray | `view.theme.dark` | done | Dark studio theme. |
| `comment.note` | Add a sticky note | `annot.note` | done | Sticky note tool. |
| `comment.freetext` | Add a text box | `annot.freetext` | done | Text box tool. |
| `comment.highlight` | Highlight text | `annot.highlight` | done | Highlight markup tool. |
| `comment.underline` | Underline text | `annot.underline` | done | Underline markup tool. |
| `comment.strikeout` | Strikethrough text | `annot.strikeout` | done | Strikethrough markup tool. |
| `comment.squiggly` | Squiggly underline text | `annot.squiggly` | done | Squiggly underline markup tool. |
| `comment.freehand_highlight` | Freehand-Highlight | `annot.freehand_highlight` | done | Freehand highlight tool (Engine Shape::FreehandHighlight). |
| `comment.ink` | Draw freehand | `annot.ink` | done | Freehand ink tool. |
| `comment.line` | Draw a line | `annot.line` | done | Line tool. |
| `comment.arrow` | Draw an arrow | `annot.arrow` | done | Arrow tool. |
| `comment.square` | Draw a rectangle | `annot.rectangle` | done | Rectangle tool. |
| `comment.circle` | Draw an oval | `annot.ellipse` | done | Oval tool. |
| `comment.polygon` | Draw a polygon | `annot.polygon` | done | Polygon tool (drag out vertices or annot.add points). |
| `comment.polyline` | Draw connected lines | `annot.polyline` | done | Connected-lines tool. |
| `comment.cloud` | Draw a cloud | `annot.cloud` | done | Cloud tool (Engine Polygon with cloud border). |
| `comment.callout` | Add a callout | `annot.callout` | partial | Callout tool with leader line and composer. Refused on turned pages until the engine draws it upright there ([proposed fix](https://github.com/storytold/pdfcraft/pull/5354)). |
| `comment.caret` | Insert text | `annot.caret` | done | Insert-text caret tool. |
| `comment.replace` | Replace text | `annot.replace` | partial | Replace Text: grouped strikeout + caret with replacement text. Refused on turned pages until the engine places the caret right there ([proposed fix](https://github.com/storytold/pdfcraft/pull/10777)). |
| `comment.attach` | Attach a file | `annot.attach` | done | FileAttachment annotation tool and automation; edit.attach handles document-level attachments. |
| `comment.eraser` | Erase drawings | `annot.eraser` | done | Eraser drag tool and automation (Engine Edit::EraseInk). A stroke that touches no line still adds an undo step ([our fix for the engine](https://github.com/storytold/pdfcraft/pull/11920)). |
| `form.fields` | Form fields panel | `form.fields` | done | Toggles the form fields panel. |
| `form.clear` | Clear form | `form.clear` | done | Resets form fields to defaults. |
| `comment.flatten` | Flatten comments | `comment.flatten` | done | Engine Edit::Flatten comments. |
| `comment.import` | Import comments… | `comment.import` | done | Engine Edit::ImportData from XFDF/FDF or another PDF. |
| `comment.stamp` | Add a stamp | `comment.stamp` | partial | Built-in stamps and custom file stamps via command/modal; no persisted custom stamp library. |
| `comment.export` | Export all comments to data file… | `comment.export` | done | Exports every comment as XFDF/FDF off the UI thread. |
| `comment.hide_all` | Hide all comments | `comment.hide_all` | done | Toggles Session::set_hide_comments. |
| `comment.summarize` | Summarize comments | `comment.summarize` | done | Engine summarize_comments off the UI thread, opens a new summary PDF. |
| `form.import_data` | Import form data… | `form.import_data` | done | Imports form data/comments (XFDF, FDF, XML, XDP, CSV, text). |
| `form.export_data` | Export form data… | `form.export_data` | done | Exports form data/comments off the UI thread. |
| `standards.pdfa` | PDF/A… | `standards.pdfa` | done | PDF/A dialog, verification and conversion off the UI thread. |
| `actions.wizard` | Action Wizard… | `actions.wizard` | done | Action Wizard with built-in and custom actions over files off the UI thread. |
| `actions.distribution` | Prepare for distribution… | `actions.distribution` | done | Prepare for Distribution preset. |
| `actions.optimize_scans` | Optimize scanned documents… | `actions.optimize_scans` | done | Optimize Scanned Documents preset. |
| `doc.compare` | Compare files… | `doc.compare` | done | Document compare off the UI thread with progress/cancel. |
| — | — | `comment.carry_over` | done | Quire's own: brings an older version's comments over to the same words; unsure ones are shown one by one with a picture of the likely spot. |
| — | — | `view.board`, `board.*` | done | Quire's own: research boards with passages, figures and notes, each leading back to its source. |
| — | — | `help.check-updates`, `help.auto-updates`, `help.whats-new` | done | Quire's own: signed updates from within the app, and what each version brought. |
| `form.detect` | Detect form fields | `form.detect` | done | Detects form fields off the UI thread with progress/cancel. |
| `form.merge_data` | Merge data files into spreadsheet… | `form.merge_data` | done | Merges data files into a CSV spreadsheet off the UI thread. |
| `form.flatten` | Flatten form fields | `form.flatten` | done | Flattens form fields (optionally comments). |
| `form.prepare` | Prepare a form | `form.prepare` | done | Prepare a form mode with field tools and properties. |
| `form.tab_order.row` | Tab order: by rows | `form.tab_order.row` | done | Sets page tab order by rows. |
| `form.tab_order.column` | Tab order: by columns | `form.tab_order.column` | done | Sets page tab order by columns. |
| `form.tab_order.structure` | Tab order: by document structure | `form.tab_order.structure` | done | Sets page tab order by document structure. |
| `form.calculation_order` | Calculation order | `form.calculation_order` | done | Shows/sets calculated-field calculation order. |
| `edit.text` | Add text | `edit.text` | done | Add text tool and dialog. |
| `edit.edit_text` | Edit text & images | `edit.edit_text` | done | Edit text blocks and images tool. |
| `edit.link` | Add or edit links | `edit.link` | done | Create/edit links tool (L). |
| `edit.attach` | Attach a file… | `edit.attach` | done | Attaches a file at document level. |
| `edit.links_from_urls` | Create links from URLs | `edit.links_from_urls` | done | Creates links from URLs off the UI thread. |
| `edit.remove_links` | Remove all links | `edit.remove_links` | done | Removes all links. |
| `edit.bates` | Add Bates numbering… | `edit.bates` | done | Bates numbering dialog/edit. |
| `edit.bates_files` | Add Bates numbering to files… | `edit.bates_files` | done | Bates numbering over multiple files off-thread. |
| `edit.image` | Add image… | `edit.image` | done | Add image dialog. |
| `redact.mark` | Redact text and images | `tool.redact` | done | Redact tool drags rectangular marks; redact.mark takes a rectangle; redact.mark-selection/matches handle text. |
| `redact.pages` | Redact pages… | `redact.pages` | done | Marks whole pages for redaction with the current properties. |
| `redact.search` | Find text and redact… | `redact.search` | done | Find text/words/patterns off the UI thread and mark every match. |
| `redact.properties` | Redaction properties… | `redact.properties` | done | Redaction mark fill, outline, opacity, overlay text and font look. |
| `redact.apply` | Apply redactions… | `redact.apply` | done | Applies redactions with confirmation modal/automation. |
| `redact.clear` | Clear redaction marks | `redact.clear` | done | Clears pending redaction marks. |
| `protect.remove_hidden` | Remove hidden information… | `document.sanitize` | done | Checklist to remove chosen hidden-information categories (Engine Edit::RemoveHidden); document.hidden-info lists counts. |
| `redact.sanitize` | Sanitize document… | `document.sanitize` | done | Sanitize Document with all categories (Engine Edit::Sanitize). |
| `form.field.properties` | Field properties… | `form.field.properties` | done | Field Properties dialog and automation. |
| `form.add.text` | Add a text field | `form.add.text` | done | Text field tool/automation. |
| `form.add.text_table` | Add text field table | `form.add.text_table` | done | Text field table tool/automation. |
| `form.add.checkbox` | Add a checkbox | `form.add.checkbox` | done | Checkbox tool/automation. |
| `form.add.radio` | Add a radio button | `form.add.radio` | done | Radio button tool/automation. |
| `form.add.combo` | Add a drop-down list | `form.add.combo` | done | Drop-down list tool/automation. |
| `form.add.list` | Add a list box | `form.add.list` | done | List box tool/automation. |
| `form.add.button` | Add a button | `form.add.button` | done | Push button tool/automation. |
| `form.add.image` | Add an image field | `form.add.image` | done | Image field tool/automation. |
| `form.add.date` | Add a date field | `form.add.date` | done | Date field tool/automation. |
| `form.add.signature` | Add a digital signature field | `form.add.signature` | done | Digital signature field tool/automation. |
| `sign.digital` | Digitally sign | `sign.digital` | done | PKCS#12 signing dialog and command. |
| `sign.certify` | Certify (visible signature) | `sign.certify` | done | Visible certification with DocMDP permissions. |
| `sign.certify_invisible` | Certify (invisible signature) | `sign.certify_invisible` | done | Invisible certification. |
| `sign.validate` | Validate all signatures | `sign.validate` | done | Validates all signatures and trust. |
| `sign.panel` | Signatures panel | `sign.panel` | done | Signatures sidebar panel. |
| `sign.fill.text` | Fill & Sign: add text | `sign.fill.text` | done | Fill & Sign text tool. |
| `sign.fill.check` | Fill & Sign: checkmark | `sign.fill.check` | done | Fill & Sign checkmark tool. |
| `sign.fill.cross` | Fill & Sign: cross | `sign.fill.cross` | done | Fill & Sign cross tool. |
| `sign.fill.dot` | Fill & Sign: dot | `sign.fill.dot` | done | Fill & Sign dot tool. |
| `sign.fill.line` | Fill & Sign: line | `sign.fill.line` | done | Fill & Sign line tool. |
| `sign.fill.date` | Fill & Sign: date | `sign.fill.date` | done | Fill & Sign date tool. |
| `sign.fill.signature` | Fill & Sign: sign | `sign.fill.signature` | done | Fill & Sign signature tool. |
| `sign.fill.initials` | Fill & Sign: initials | `sign.fill.initials` | done | Fill & Sign initials tool. |
| `sign.fill.signature.change` | Fill & Sign: change signature | `sign.fill.signature.change` | done | Change signature (text or strokes). |
| `sign.fill.signature.remove` | Fill & Sign: remove saved signature | `sign.fill.signature.remove` | done | Remove saved signature. |
| `sign.fill.initials.remove` | Fill & Sign: remove saved initials | `sign.fill.initials.remove` | done | Remove saved initials. |
| `sign.fill.initials.change` | Fill & Sign: change initials | `sign.fill.initials.change` | done | Change initials. |
| `export.image` | Export to image… | `export.image` | done | Exports pages to PNG/JPEG/TIFF off the UI thread. |
| `optimize.reduce` | Reduce file size… | `document.optimize` | done | Reduce File Size through Engine optimize_job off the UI thread with progress/cancel. |
| `optimize.advanced` | Optimize PDF… | `optimize.advanced` | done | PDF Optimizer dialog and automation (images, compatibility, clean-up, discard categories), off the UI thread. |
| `optimize.audit` | Audit space usage… | `optimize.audit` | done | Engine space audit off the UI thread with modal table and JSON. |
| `export.text` | Export to text… | `export.text` | done | Exports reading-order text off the UI thread. |
| `export.docx` | Export to Word… | `export.docx` | done | Engine Word export off the UI thread. |
| `export.pptx` | Export to PowerPoint… | `export.pptx` | done | Engine PowerPoint export off the UI thread. |
| `export.html` | Export to HTML… | `export.html` | done | Engine HTML export off the UI thread. |
| `export.rtf` | Export to RTF… | `export.rtf` | done | Engine RTF export off the UI thread. |
| `app.preferences` | Preferences… | `app.preferences` | partial | Preferences modal covers theme, page gaps, rulers, field highlight and read mode; not every PdfCraft preference (language, scale, date formats) is present. |
| `tools.js_console` | JavaScript console… | `tools.js_console` | done | Sandboxed JavaScript console. |
| `tools.document_js` | Document JavaScripts… | `tools.document_js` | done | Document JavaScripts list/editor. |
| `ocr.recognize` | Recognize text… | `ocr.recognize` | done | Recognize text off the UI thread with progress/cancel. |
| `ocr.enhance_camera` | Enhance camera image | `ocr.enhance_camera` | done | Enhance camera image tool. |
| `ocr.enhance` | Enhance scanned file… | `ocr.enhance` | done | Enhance scanned file off the UI thread. |
| `ocr.recognize_batch` | Recognize text in multiple files… | `ocr.recognize_batch` | done | Batch OCR over files off the UI thread. |
| `ocr.correct` | Correct recognized text… | `ocr.correct` | done | Correct recognized text editor. |
| `a11y.check` | Check for accessibility… | `a11y.check` | done | Accessibility check off the UI thread with progress/cancel. |
| `a11y.find_untagged` | Find untagged content | `a11y.find_untagged` | done | Finds untagged content. |
| `a11y.autotag` | Automatically tag PDF | `a11y.autotag` | done | Engine AutoTagText. |
| `a11y.report` | Open accessibility report | `a11y.report` | done | Accessibility report. |
| `a11y.reading_options` | Change reading options… | `a11y.reading_options` | done | Reading options dialog. |
| `a11y.alt_text` | Add alternate text… | `a11y.alt_text` | done | Alternate text editor. |
| `a11y.autotag_fields` | Tag form fields | `a11y.autotag_fields` | done | Tags form fields. |
| `a11y.tags` | Tags panel | `a11y.tags` | done | Tags tree panel. |
| `export.all_images` | Export all images… | `export.all_images` | done | Exports every embedded image off the UI thread. |
| `edit.header_footer` | Add header & footer… | `edit.header_footer` | done | Add header & footer. |
| `edit.header_footer.update` | Update header & footer… | `edit.header_footer.update` | done | Update header & footer. |
| `edit.header_footer.remove` | Remove header & footer | `edit.header_footer.remove` | done | Remove header & footer. |
| `edit.watermark` | Add watermark… | `edit.watermark` | done | Add watermark. |
| `edit.watermark.update` | Update watermark… | `edit.watermark.update` | done | Update watermark. |
| `edit.watermark.remove` | Remove watermark | `edit.watermark.remove` | done | Remove watermark. |
| `edit.background` | Add background… | `edit.background` | done | Add background. |
| `edit.background.update` | Update background… | `edit.background.update` | done | Update background. |
| `edit.background.remove` | Remove background | `edit.background.remove` | done | Remove background. |
| `protect.password` | Protect using password… | `protect.password` | done | Open/permissions passwords and permissions. |
| `protect.remove` | Remove security | `protect.remove` | done | Removes password security. |
| `protect.unlock` | Enter permissions password… | `protect.unlock` | done | Enters owner password to lift restrictions. |
| `protect.properties` | Security properties… | `protect.properties` | done | Security properties tab. |
| `page.organize` | Organize pages | `view.organize` | done | Virtualized page organizer grid. |
| `bookmark.add` | New bookmark | `bookmark.add` | done | New bookmark via Engine Edit::AddBookmark. |
| `bookmark.from_structure` | New bookmarks from structure | `bookmark.from_structure` | done | Engine Edit::BookmarksFromStructure. |
| `bookmark.from_text_styles` | New bookmarks from text styles… | `bookmark.from_text_styles` | done | Style chooser modal and automation via Engine Edit::BookmarksFromTextStyles, styles read off the UI thread. |
| `page.rotate` | Rotate pages clockwise | `pages.rotate-right` | done | Rotate selected pages clockwise. |
| `page.rotate_ccw` | Rotate pages counterclockwise | `pages.rotate-left` | done | Rotate selected pages counterclockwise. |
| `page.delete` | Delete pages | `pages.delete` | done | Deletes selected pages (keeps at least one). |
| `page.insert_blank` | Insert blank page | `pages.insert-blank` | done | Inserts a blank page after the selection. |
| `page.rotate_dialog` | Rotate pages… | `page.rotate_dialog` | done | Range, direction, orientation and odd/even rotation dialog and automation. |
| `page.duplicate_before` | Duplicate & insert before | `page.duplicate_before` | done | Duplicates selected pages before the first. |
| `page.duplicate` | Duplicate & insert after | `pages.duplicate` | done | Duplicates selected pages after them. |
| `page.reverse` | Reverse pages | `pages.reverse` | done | Reverses selected pages or the document. |
| `page.crop` | Crop pages | `page.crop` | done | Crops pages by displayed-point rectangle, margins or reset; dialog and automation. |
| `page.boxes` | Set page boxes… | `page.boxes` | done | Sets or removes Media/Crop/Bleed/Trim/Art boxes by margins/rect/remove; dialog and automation. |
| `page.insert` | Insert pages from file… | `pages.insert-from-file` | done | Inserts pages from another PDF after the selection. |
| `page.replace` | Replace pages… | `page.replace` | done | Replaces page content from another PDF (Engine Edit::ReplacePages). |
| `page.extract` | Extract pages… | `pages.extract` | done | Extracts pages into a new unsaved document. |
| `page.split` | Split document… | `file.split` | done | Splits into NAME-part-XX.pdf by page count or selection. |
| `page.number` | Number pages… | `page.number` | done | Number pages with style, prefix and start; later pages keep labels. |
| `prepress.marks` | Add printer marks… | `prepress.marks` | done | Printer marks dialog/edit. |
| `prepress.marks.remove` | Remove printer marks | `prepress.marks.remove` | done | Removes printer marks. |
| `prepress.convert_colors` | Convert colours… | `prepress.convert_colors` | done | Colour conversion off the UI thread with progress/cancel. |
| `prepress.hairlines` | Fix hairlines… | `prepress.hairlines` | done | Hairline fixing off the UI thread with progress/cancel. |
| `page.properties` | Page properties… | `page.properties` | done | Reads/sets page tab order (Engine Edit::SetTabOrder). |
| `help.shortcuts` | Keyboard shortcuts | `help.shortcuts` | done | Searchable keyboard shortcuts window. |
| `help.discord` | Join the ArtCraft Discord | `—` | not supported by engine | Intentionally omitted: no external help/branding links in the UI. |
| `help.app_page` | PdfCraft web page | `—` | not supported by engine | Intentionally omitted: no external help/branding links in the UI. |
| `help.github` | PdfCraft on GitHub | `—` | not supported by engine | Intentionally omitted: no external help/branding links in the UI. |
| `help.website` | ArtCraft website | `—` | not supported by engine | Intentionally omitted: no external help/branding links in the UI. |
| `help.check_updates` | Check for updates… | `—` | not supported by engine | Intentionally omitted: Quire has no update checker or external links. |
| `help.about` | About PdfCraft | `help.about` | done | About Quire with version, engine version, credits and licenses. |

## Quire commands added for this parity sweep

In addition to the pre-existing Quire command families, this sweep added:
- Page operations: `page.copy`, `page.cut`, `page.paste`, `page.duplicate_before`, `page.crop`, `page.boxes`, `page.number`, `page.rotate_dialog`, `page.properties`, `page.replace`.
- File and document: `file.pin_folder`, `file.unpin_folder`, `file.close-all`, `file.revert`, `file.word_count`, `optimize.advanced`, `optimize.audit`.
- Comments: `annot.squiggly`, `annot.freehand_highlight`, `annot.polygon`, `annot.polyline`, `annot.cloud`, `annot.callout`, `annot.caret`, `annot.attach`, `annot.eraser`, `annot.replace`, `comment.copy`, `comment.paste`, `comment.flatten`, `comment.hide_all`, `comment.summarize`, `comment.export`, `comment.import`, `comment.stamp`; `annot.add` accepts the new shapes.
- Redaction: `redact.pages`, `redact.search`, `redact.properties`.
- Bookmarks: `bookmark.add`, `bookmark.from_structure`, `bookmark.from_text_styles`.
- View and UI: `view.page_gaps`, `view.rulers`, `view.fit_width_scrolling`, `view.fit_one_page`, `view.fit_visible`, `view.marquee_zoom`, `view.theme.system`, `view.theme.light`, `view.theme.dark`, `view.next_tab`, `view.previous_tab`, `view.previous_view`, `view.next_view`, `view.focus_page_input`, `ui.dock.reset`, `app.preferences`.

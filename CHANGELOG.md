# What's new in Quire

Each release's section here is what its release page and Quire's own update
window show.

## Unreleased

- On Linux, task managers such as btop show Quire as "quire". The AppImage was listed as "AppRun".
- Quire needs less memory for long documents, and gives most of it back when you stay on a page or close the document.

## 0.6.1

- **A hidden layer stays hidden after a page is deleted or a redaction applied.** With the next changes it could
  appear on the page, and another layer disappear.
- Two Quires open at once no longer overwrite each other's research boards, recent files, pinned folders, reading
  places and action sequences: each takes over what was changed in the other when you turn to it.
- The pictures of a research board whose saved state can't be read are kept with it. They were deleted after a day.
- Closing Quire in the middle of background work, such as a search or the picture of a file just saved, can no
  longer make it crash on the way out.
- In the bookmarks, the arrow keys go on from the collapsed chapter that hides the chosen bookmark, not from the top.
- A research board keeps some of what is on it in sight when the window gets smaller.

## 0.6.0

### Read Aloud

- **Quire reads to you**, with a natural voice that runs on your own computer. The sentence and the word
  you hear are marked on the page. Click a word to go on from there, choose who reads and how fast, or
  skip a sentence. View > Read Aloud, or Ctrl+Shift+U.
- The voice is downloaded once, 174 MB, and only if you say yes. What you read never leaves your
  computer. English only, for now.

### Your language on the page

**Forms, comments, signatures and added text can be in Chinese, Japanese, Korean, Arabic, Hebrew, Thai, Hindi, Bengali,
Tamil and 12 other scripts.** Before, they showed question marks or were refused. The first time you write in one,
Quire asks to download its font, between 0.1 and 17 MB, and works offline after that. Only the characters you use go
into the PDF, so it stays small, and everyone sees them. Tools > Edit PDF > Fonts for Other Languages has them all.

### Screen readers

Screen readers now read the document, not only the buttons around it: headings, lists, tables and picture
descriptions as a tagged PDF has them, and paragraphs in reading order in one without tags. On a page with no text,
such as a scan, they say how to make it readable. Tabs, messages and the command palette are read out too.

### Faster to start

A PDF is read while the window opens, not after it. The first page of a document of 1276 pages is on the screen 0.32
seconds after launch, down from 0.38.

### Fixed

- Closing a dialog while its colour field or a number field was in use, in Watermark and Background for instance,
  crashed Quire.
- Every dialog fits a small window: long ones scroll, with a bar, and keep their buttons in view.
- Read Aloud's bar fits a small window too; its close button was out of reach.
- The box for a picture file in Watermark and Background is wide enough to read.
- Closing a document while Split Document, Revert or Go to Page is open, or the page organizer is shown, no longer
  ends Quire.
- An empty note on the research board takes only itself back, not what was changed after it.
- In Read Mode the hidden research board no longer takes the keys: Delete could remove a card nobody saw.
- With a screen reader on, more than 24 pages in view no longer keep Quire reading them over and over.
- Screen readers are told what every field, list and tab in the dialogs is called.
- The words in Verify Text can be reached with Tab, and Next low scrolls to the word.
- The research board can be reached with Tab, and nothing lands on it once it is closed.
- Dialogs about unsure comments and about what takes up space close with their document.
- Recognizing text in many files works without an open document, and says so when files couldn't be read.
- A file chosen to be replaced by recognized text is replaced. Quire asks for another name only if it was typed.
- Files for text recognition are fetched only once it is sure that the document may be read.
- Read Aloud goes on properly when pages were changed or deleted while it was paused.
- Closing the offer of a font with Escape counts as Not Now.
- The older version of a document is read in the background when its comments are carried over.
- The previews for watermarks, backgrounds, headers and Bates numbers are drawn by the engine: they show exactly what
  will be on the page, with its picture, rotation, date and page number.
- Fit Page no longer jumps to other pages in a document with pages of different sizes.
- Previous Page and "Go to page" work when pages are shown small or side by side.
- Page Down and Page Up go through a page taller than the window before turning it, and the arrow keys scroll.
- The Link tool changes or deletes a link you click.
- Bookmarks can be named, renamed and deleted; they go to their place on the page, and those to a web address open it.
- One eraser stroke never takes a comment it didn't touch.
- Dragging over highlighted text selects the text instead of moving the highlight; comments can't be dragged off
  their page.
- The right-click menu is about the comment under the pointer.
- A click with Highlight no longer marks a single letter.
- Text being typed in a paragraph is applied, not dropped, when pages are added, moved or removed, or on Undo.
- Pages no longer flash white after each edit.
- The System theme follows the system while Quire is open.
- Layers with the same name can each be switched.
- Dragging a selection past the edge of the view scrolls on, and after a double or triple click it goes on by whole
  words or lines.
- With one page at a time, the wheel goes from page to page and no longer stops between two.
- Rulers measure from the page's corner and have numbers.
- A snapshot of a turned page comes out turned.
- Find: an edit or another tab no longer jumps back to the first match, closing it clears the marks in every tab, and
  F3 after closing searches again. Marking matches for redaction waits until every page has been searched.
- Compare: a page added or removed no longer makes all later ones count as changed, a difference opens the page it is
  on, pages that look different are listed, and an open document is compared as it is on the screen.
- Advanced Search says which files it couldn't read and where it stopped, and works without an open document.
- Comparing files and cleaning up a scan fit into small windows. Their close button could be outside.
- An error about a file whose name has Japanese or Arabic letters, for example, is shown. It was replaced by one about a
  missing font.
- Correcting a removed word while verifying recognized text counts it as verified again, and an exported PDF is no longer
  reported as failed when the document changed meanwhile.
- Clicking a research board's name opens the menu to change, add, rename and delete boards. It did nothing.
- `optimize.advanced` with `image_downsample` false leaves grey pictures alone too.
- Read Aloud says 1,000th, 3.50 and very long numbers as they are written, and 9:00 before a word like "among".
- Fetching the voice later no longer starts reading something that was given up before.
- Add Text, Add Image and Link Properties close with their document. Pressing OK after it was closed crashed Quire.
  The question before a web address is opened closes too.
- Long messages wrap instead of running out of the window.
- Files opened for comparing, checking or converting never run their scripts.
- Polygons, clouds and connected lines are made by clicking their corners, so their sides are straight. A double click
  or Enter ends them, Backspace takes a corner back and Escape gives up.
- The eraser takes away what its trace covers, and no more.
- Callouts and Replace Text are refused on turned pages, with the reason. They came out sideways.
- An empty text box or reply is no longer added without being seen, and importing comments always says what came of it.
- Text larger than 500 pt keeps its size when it is opened and left alone, and text on pages with their own unit is
  edited at its real size.
- Flipping a picture goes by what is on the screen when the view is turned.
- The measuring bar shows the right scale on cropped pages; the scale dialog stays with the page it was opened for and
  asks about "1,000"; a measurement half drawn ends when the page changes.
- Asking for a picture's alternate text through a command no longer deletes it.
- Tag properties you typed are kept when you choose another tag.
- The page list, bookmark tools, reports and lists of results work with Tab and the arrow keys, and have names for
  screen readers.
- Changing one setting of a header or footer through a command keeps its texts; feet and yards measure right.
- **Recognize Text works without Tesseract.** Quire's own engine never had the files it reads with, so on most
  computers it only gave an error. It now offers to download them the first time, 12 MB, and works offline after
  that. It reads English; for a language it can't read, it says that Tesseract is needed instead of guessing.
- Find and Replace says why it left matches alone, such as a font that can't draw the new text.
- Converting colours says beforehand that gradients and patterns keep theirs.
- Some searches ended with an empty green message.
- Changing one thing about a link by command no longer resets its colour and width.
- **In "Save changes?" and "Restore Unsaved Documents", pressing Enter at once threw the work away**, as the keyboard
  started on that button. It now saves, and restores.
- On a Mac, a PDF opened from Finder or with "Open With" started Quire without the PDF.
- On a new Windows, Quire could fail to start because of a missing `VCRUNTIME140.dll`. It no longer needs it.
- A file whose name isn't valid Unicode no longer ends Quire at start.
- Redacting whole pages also removes what a page's crop hides. It stayed in the file before. Find text and redact also
  looks in hidden comments, and names pages it couldn't read to the end.
- Certifying uses the "Permitted actions" you choose. It always allowed filling in forms.
- Closing a document with its Print, Sanitize or redaction dialog open could end Quire.
- Printing with "Fit" fits the paper in the printer. Before, a larger document was cut off, or refused on Windows.
- Export to Text never replaces a file that is already there.
- The Action Wizard can recognize text without having done it elsewhere first, and says why a file failed.
- Buttons in a form work: they clear it, turn pages, show and hide fields, open addresses and run their script. An image
  field asks for its picture.
- A form field for several lines takes several lines. Text a field refuses stays, to be put right.
- The Fields panel shows dots for a password field.
- Save As works for signed documents, and their signatures stay valid.
- Revert no longer clears undo when there is nothing to revert, and doesn't claim to have worked after a crash was
  recovered from.
- The Delete key deletes pages only when some are selected. It used to delete the page being read.
- Several selected pages can be dragged together, and Rotate Pages turns the selected ones. An empty Pages field means
  all pages, as it says.
- Combining files says why one was left out.
- A file opened by a relative path is found again after an update or a crash.
- A document whose restrictions were lifted with its password can be signed.
- Of several attachments with one name, the one chosen is opened or saved. More types of attachment that could run a
  program are only ever saved.
- The question before trusting a signer says when that also trusts everyone the signer issues certificates to.
- Preferences has a switch for the scripts in documents. What they say is shown, and what they print is in the
  JavaScript console.
- Required form fields that are still empty have a red outline. Tab starts at the first field of the page you are on.
- Highlighting of form fields is remembered.
- Preparing a form: small fields can be moved, a Time field takes times, and a currency keeps its space.
- The Print dialog lists your printers, prints on both sides and in black and white, and fits pages to the paper the
  printer is set to. On Windows, pages with transparent parts or large pictures are prepared for drivers that print
  them wrongly. It says so when there is no printer.
- Dropdowns and lists in forms work from the keyboard: the arrows, a letter, Enter and Escape.
- A field whose font lacks a character you typed says so, instead of only showing a question mark.
- Turning a page while a paragraph is being edited no longer throws away what was typed.
- After redacting, Quire says when some text couldn't be read and so wasn't searched for elsewhere.
- Quire goes on working while it opens a large file.
- What you are still typing is part of the minute's backup too, and backing up a large file no longer holds up the
  window.
- Cancelling Split removes the parts it had written. `~` in its folder means your home folder.
- A file you make, and a copy made with Save As, are among the recent files. One that was missing can be opened as soon
  as its drive is back, and on Windows the list no longer writes `\\?\` before folders.
- Cancel stops a job only while nothing has been written or sent yet. It could say "Cancelled" about a document that
  was printed, or a file that was signed.
- A dropdown that allows it takes text of your own. Pressing a signature field signs it.
- "1-3" means the same pages in Print, Export and every dialog: the ones numbered so in the page box. `(3)` is always
  the third page.
- Set Page Boxes shows the numbers of the box you choose. It showed those of the crop box for all of them.
- Find text and redact also finds what a page's crop hides.
- Create PDF from a text file or the clipboard writes every language that Add Text does.
- An action whose script fails says so for that file, and writes none.
- The JavaScript console zooms, goes to a field and opens an address when a script asks, and names what it doesn't do.
- Opening an attachment says when no program opens that kind of file.
- A comment you are still typing counts as unsaved: closing asks, and the backup has it. It was lost without a word.
- The eraser works on a page with a locked drawing. It refused the whole stroke.
- Clicking a picture with an unsteady hand no longer moves it.
- A drawn signature starts where you click. The empty space left of it on the pad came along.
- A comb field asks how many characters it takes. It was set to 10 without a word.
- F10 opens the menu bar, and Left and Right go from menu to menu.
- Closing Quire with the window manager, such as with a keyboard shortcut, crashed it at the very end, and
  a note being written on the research board was lost.

## 0.5.2

### Safer

- **Trusting a signer shows who it is first**, with the certificate's fingerprint to compare. Trusted
  Signers, in the Signatures panel, lists them and takes trust back.
- **A link to the web asks before it opens**, with the site it really leads to. Once for each site in a
  document: pages can be covered with links that nobody sees.
- **Split and Export never replace a file.** If a name is taken, the new file gets a number.
- Text extraction for agents respects documents that forbid copying.
- Closing the password dialog with Escape forgets what was typed there, and reverting a document removes
  its crash copy at once.
- Updated packages with known security problems on Linux.

### Fixed

- Closing a document while a dialog or file picker was open for it could crash Quire.
- Dialogs close when you switch to another document, so they can't change the wrong one.
- Finding form fields, converting colours, fixing hairlines and checking PDF/A no longer use results
  from before an edit made in the meantime.
- Exporting measurements writes those of the document you started from.
- Switching between tagged documents with the Tags panel open no longer freezes Quire.

### Faster

- Documents with hundreds of comments stay smooth with the Comments panel open.
- Find Selection and searching a folder no longer make the window wait, nor do recent files on a slow
  network drive.
- Forms with thousands of fields or options stay quick, and so does pointing at pages in long documents.

## 0.5.1

### Your files are safer

- **Save asks first if another program changed the file** while you had it open. You can save a copy,
  overwrite it or cancel. Before, Save silently replaced the other version.
- **Bates numbering never replaces a file.** With an output folder chosen, it could overwrite the
  originals or other files of the same name.
- **Protected documents come back after a crash.** Quire asks for their password; before, it couldn't
  restore them.
- **Text that can't be applied stays open** when you change the tool or the tab, instead of being lost.
- **Signing includes what you are still typing.**
- **A new version of a file is checked before it replaces the old one.**
- **Several Quire windows running at once keep each other's settings**, and a power cut can't leave the
  settings file empty.

### Privacy

- **Find Text and Redact also finds text in hidden layers.** They are in the file, for anyone to show.
- **The picture on the home screen goes as soon as a file is saved**, so that it can't show what was
  just redacted.
- **Documents that forbid copying are respected everywhere**: also by Copy, snapshots, the research
  board and comment export.
- Password fields in forms show dots while you type.
- Searching a folder and signing don't run the scripts in a PDF.

### Fixed

- Clicking the page number opens Go to Page again.
- An update that was found is offered again after a restart, instead of up to a day later.
- On Windows, file dialogs start in your home folder when there is no better place.

## 0.5.0

### A new look

- **One bar at the top** holds the menus, your open files and command search. The page gets the rest.
- **The tools float in a dock** at the bottom, with the page number and zoom beside it. They slide
  away while you scroll. The page number and zoom used to be in a bar below the page.
- **Quire is green now**, icon included, so that red is left to mean delete or error.
- **Pick your colour.** Eight are ready in View, Accent Colour, and any other is in Preferences.
- **The home screen shows the first page of your recent files.** The pictures stay on your computer,
  files with a password never get one, and Clear deletes them.
- The light and dark themes, panels, tool bars and dialogs are redrawn to match.
- In a narrow window the research board is below the page instead of squeezing it.
- The research board has a button in the top bar.
- Dragging the side panel or the board makes the others give way, and the page always keeps room to
  be read. Page pictures in the side panel grow with it.
- The slider for the size of the page pictures is gone: they are as big as the panel lets them.
- The arrow keys work in the menus, and into their submenus.
- Nothing slides if your system asks for less motion.
- Submenus open beside their item instead of over the menu, and a click no longer closes them.

### Privacy

- Quire's own folder, with your saved signature, recovered files and trusted certificates, can only
  be read by you. Other accounts on the same computer could read it before.

## 0.4.0

### Updates from within Quire

- **Quire updates itself.** It looks for a new version once a day and shows it in the title bar,
  with what's new. Nothing is downloaded until you say so. Your files open again after the restart.
- Every update is checked against Quire's own signature before it is installed.
- Turn the daily look off, or look right away, in the Help menu.

### Research board

- **Collect what you read.** Open the board with Ctrl+Shift+B and drag selected text onto it, from
  any PDF. Click a card's source to go back to where you read it.
- **Figures and notes.** Put any area of a page on the board as a picture, and double-click empty
  space to write a note.
- **Room to think.** Drag empty space to move around, zoom, resize and colour cards, select several
  at once, or let Quire tidy them up. Keep as many boards as you like.
- Works from the keyboard, with its own undo.

### Editing text

- **Text is edited where it stands.** Click a paragraph and type: the words stay on their own lines,
  in the page's font, size and colour, with no box over the text around them.
- A line that gets too long wraps at the page's margin instead of being cut off, and Quire tells you
  if the longer text covers something else.
- Opening a paragraph no longer pushes the page down, and the menus in the bar no longer overlap.

### Fixed

- After the window or a side panel changed the size of the page, clicks could land a line too low.
- After many edits, a page could show or search an older state of itself.

This is the last version you have to download by hand: 0.3.0 and older can't update themselves.

## 0.3.0

- **Links that peek.** Rest on a link to see the page it leads to, click to go there, and Previous
  View brings you back.
- **Files remember.** Each file reopens where you left off, in the layout you read it in.
- **Carry Over Comments.** Got a new version of a document? Quire moves the old version's comments
  to the same words, and shows you the unsure ones one by one with a picture of the likely spot.
  Password-protected old versions work too.

## 0.2.5

- Fixes from a full review of the code, and a newer PDF engine.
- Tests that drive the whole app the way a person does.

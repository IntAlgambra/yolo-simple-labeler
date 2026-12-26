# Simple Labeler

> [!WARNING]
> **Disclaimer:** this is a purely vibe-coded app, written with an AI coding assistant for personal use. It is not maintained, and it has not been reviewed or tested to any production standard. Use it at your own risk and keep backups of your data.

A small desktop tool for drawing bounding boxes on photos and video frames and exporting them as a dataset for training [YOLO](https://docs.ultralytics.com/datasets/detect/) object detectors.

- Projects are stored as a plain folder: a SQLite database plus copies of the imported media.
- Photos (`jpg`, `jpeg`, `png`, `bmp`, `webp`) and videos (`mp4`) are imported by copy. Duplicate files are found by content hash and skipped.
- You can label photos one after another in a queue, or pick any single photo or video frame.
- Videos play frame-accurately at 0.25×–4×. You can label any paused frame, and copying boxes from the previous labeled frame makes tracking an object quick.
- You can cut unneeded parts out of an imported video without quality loss.
- A review tab shows every labeled photo and video frame with its boxes in one grid.
- Export writes a ready-to-train YOLO dataset (`data.yaml`, `images/`, `labels/`) with a configurable, deterministic train/val split.
- It ships as one native executable with no runtime and no installer.

## Requirements

| Component | Needed for | Notes |
|---|---|---|
| Windows x64 (Linux/macOS should also build) | running | Developed and tested on Windows 10/11 |
| `ffmpeg` and `ffprobe` ≥ 5.1 | video import, playback, cutting and export | Must be on `PATH` or next to `simple-labeler.exe`. Photos work without them. |
| Rust stable (edition 2024, tested with 1.100) | building from source | On Windows, the MSVC toolchain and Visual Studio Build Tools |

Without ffmpeg, the start screen shows a warning and every video action is disabled.

## Installation

### Build from source

```sh
git clone <repo-url> simple-labeler
cd simple-labeler
cargo build --release
```

The result is a single file, `target/release/simple-labeler.exe`. Copy it anywhere. For a self-contained folder, put `ffmpeg.exe` and `ffprobe.exe` next to it.

### Installing ffmpeg on Windows

Any of these works:

```sh
scoop install ffmpeg
winget install Gyan.FFmpeg
```

You can also download a build from <https://ffmpeg.org/download.html> and add its `bin` folder to `PATH`.

## Usage

### 1. Create or open a project

On the start screen:

- **New project…**: enter a name, pick a location and add one or more labels (class names). Press Enter after each label to add it. **Create** makes `<location>/<name>/`.
- **Open project…**: pick an existing project folder (one that contains `project.sqlite`).
- **Recent projects**: click a name to reopen one of the last 10 projects you opened or created. **✖** removes an entry from the list but leaves the project folder alone. The list is stored in `%APPDATA%\simple-labeler\recent.json` (`~/.config/simple-labeler/recent.json` on Linux/macOS). If that file is corrupt, it is recreated as an empty list on start.

### 2. Import media

The project screen has a **Photos** tab, a **Videos** tab and a [**Review**](#5-review-labeled-data) tab. The Photos and Videos tabs can show **All**, **Labeled** or **Unlabeled** items.

A line under the toolbar shows project statistics: how many images are labeled (labeled photos plus labeled video frames, i.e. what an export would contain) and how many of them are negative samples (labeled with no boxes), with their percentage.

- **Add photos… / Add photo folder…** (folders are scanned recursively)
- **Add videos… / Add video folder…**

A progress dialog shows while files are hashed, copied and turned into thumbnails. After that, a summary lists:
- duplicates that were skipped: `(same upload)` means the file matched another file in the same batch, `(already in project)` means it matched an earlier import
- files that failed to decode

To remove an item and its labels, right-click a thumbnail and choose **Delete from project**.

### 3. Label photos

**Start labeling** opens every unlabeled photo in turn. Double-clicking a thumbnail opens just that photo.

| Input | Action |
|---|---|
| Right mouse drag | Draw a new box |
| `1`–`9`, `0` | With no box selected: label for the *next* box only (afterwards it goes back to label 1). With a box selected: change that box's label. |
| Click a label in the side panel | Same as the number key (and the only way to choose labels 11+) |
| Left click / drag | Select or move a box. Drag a handle of the selected box to resize it. |
| `Del` / `Esc` | Delete the selected box / deselect |
| Mouse wheel, middle drag, `Home` | Zoom at the cursor, pan, fit to window |
| `Ctrl+S` | Save and move to the next photo (in single mode, save and go back) |
| **Back** | Return to the grid without saving (`● unsaved` warns you about pending edits) |

Saving a photo with no boxes still marks it as labeled, as a negative example.

### 4. Label videos

Double-click a video to open it.

| Input | Action |
|---|---|
| `Space` | Play / pause (speed selector: 0.25×, 0.5×, 1×, 2×, 4×) |
| `←` / `→` | Step one frame back / forward |
| Timeline click or drag | Seek. Ticks mark labeled frames. |
| **⏮ prev labeled / next labeled ⏭** | Jump between labeled frames |
| `C` | Copy the boxes of the nearest earlier labeled frame onto this frame |
| `Ctrl+S` | Mark the current frame as labeled even if it has no boxes (a negative example) |

Boxes can be edited only while the video is paused, with the same controls as for photos. Every box change is saved as soon as it is finished: drawing a box marks the frame (and the video) as labeled without pressing `Ctrl+S`. Deleting the last box of a frame makes it unlabeled again, unless you press `Ctrl+S` to keep it as an empty labeled frame.

#### Cut out parts of a video

Long videos often contain only a few useful parts. Turn on **Cut video** next to the speed selector to remove the rest:

1. Select a part you don't need: drag along the timeline, or go to a frame and use **[ Start here** and **End here ]** to set its ends exactly.
2. Press **Cut out**. The part turns red on the timeline. Repeat this for as many parts as you like. **Keep this part** unmarks the part at the current frame, and **Keep all** unmarks everything.
3. **Apply cuts…** removes the marked parts from the video file. Marks that aren't applied are forgotten when you leave the video.

| Input | Action |
|---|---|
| Timeline drag | Select a part |
| `[` / `]` | Start / end the selection at the current frame |
| `X` | Cut out the selected part |

- The video isn't re-encoded, so the remaining frames keep their exact quality. In return, the video can only continue at a key frame, which in YouTube videos usually comes every few seconds. The piece between that key frame and the end of your selection stays in the video and is shown in light red. A part with no key frame inside can't be cut out.
- Labels and crops of the remaining frames are kept. Labels in the removed parts are deleted.
- Applied cuts can't be undone. The file you imported the video from isn't changed, so you can import it again: a cut video no longer counts as a duplicate of its original.
- The cut video has no sound.
- While cutting, the disk needs room for a second copy of the video.

### Crop tool

Some media contain more than you want to train on, for example a video made of two video streams placed side by side, of which only one is useful. The crop tool selects the part of the image that gets exported.

- Turn it on with **✂ Crop** in the labeler toolbar or `Ctrl+R`. Press `Esc` or `Ctrl+R` again to return to drawing boxes.
- Drag with either mouse button to select the area. Drag inside it to move it, or drag its handles to resize it. Dragging outside it draws a new one.
- `Del` or **Clear crop** removes the crop. A crop that covers the whole image counts as no crop.
- The part outside the crop is shown in black and white.
- A photo has its own crop. The crop is saved as soon as you finish changing it, and it doesn't change whether anything is labeled.
- Every box must lie inside the crop. A box that sticks out is outlined in red with a ⚠ tag, and the toolbar shows a red warning. Such an image is **not exported at all**; fix the box or the crop first.

Boxes are still drawn and stored in full-image coordinates, so changing the crop later never loses labels.

#### Crops in videos

In a video, a crop applies to an interval of frames, for videos whose picture is split only for part of the time. Crops can be edited only while paused.

- A crop drawn at a frame without a crop applies from that frame until the next crop change (or the end of the video).
- Moving, resizing or removing a crop changes its whole interval.
- In crop mode, the side panel shows the interval of the current frame and has three buttons:
  - **Split here** starts a new interval at the current frame with the same crop, so the crop can then be changed from this frame on without touching earlier frames.
  - **End after this frame** stops the crop after the current frame.
  - **Use for whole video** applies the current crop to every frame.
- Cropped intervals are marked with an orange band under the timeline.
- When labeled frames have boxes outside their crop, a red **⚠ N frame(s) not exported ⏭** button appears in the toolbar. Click it to go to the next such frame.

### 5. Review labeled data

The **Review** tab shows all labeled photos and every labeled video frame as pictures with their boxes. Cropped-out parts are darkened. Hover over a picture to see its labels.

- Double-click a photo or a frame to open it for labeling. A video frame opens on its own, without playback controls.
- `←` / `→` go to the previous / next picture of the review page without returning to it. Unsaved photo edits are saved when you move on.
- `Del` with no box selected deletes the open picture from the dataset, after you confirm with **OK** or `Enter` (`Esc` cancels), and goes to the next one. For a video frame, this deletes its boxes and makes it unlabeled; the video stays as it is. A photo is deleted from the project, but the file you imported it from isn't changed. With a box selected, `Del` deletes only that box.
- **Jump to video file** (video frames only) switches to labeling the whole video, starting at that frame. There, `←` / `→` step through all frames of the video.
- `Backspace` or **Back** returns to the review page. As in the other tabs, this drops unsaved photo edits; `Ctrl+S` saves and goes back. Box changes in video frames are saved automatically.

Previews of video frames are made in the background the first time they are needed (this requires ffmpeg) and are kept in the project folder.

### 6. Edit labels

**Labels…** lets you rename labels and add new ones. Labels can't be deleted or reordered, because their order sets the YOLO class index that saved boxes refer to.

### 7. Export

**Export…** asks for a validation percentage (5–50 %, default 20) and writes:

```
<project>/export/              (replaced on every export)
  data.yaml
  images/train/  images/val/
  labels/train/  labels/val/
```

- Photos are copied byte-for-byte as `img_<id>.<ext>`. Cropped photos are decoded, cropped and written as PNG (if the original is PNG) or as JPEG (quality 95).
- Video frames are extracted as `vid_<id>_f<frame>.jpg` (JPEG quality 95), cropped if the frame has a crop.
- Each image gets a `.txt` file with one `class cx cy w h` line per box, normalized to 0–1 relative to the exported (cropped) image. Images with no boxes get an empty file.
- Images with a box outside their crop (by more than half a pixel) are skipped. After the export, a dialog lists them.
- Each photo or frame is assigned to train or val by a hash of its content and frame number. The split stays the same between exports and doesn't depend on import order. Train and val each always get at least one item.

Train with Ultralytics, for example:

```sh
yolo detect train data=<project>/export/data.yaml model=yolo11n.pt
```

## Project folder layout

```
<name>/
  project.sqlite   labels, media index, labeled frames, boxes
  media/           imported originals, named <hash16>.<ext>
  thumbs/          256 px JPEG thumbnails of media and labeled video frames
  export/          last YOLO export
```

## Implementation

Rust, GUI built with [egui/eframe](https://github.com/emilk/egui) (immediate mode, wgpu backend). Other libraries: `rusqlite` (bundled SQLite), `image`, `rfd` (native file dialogs), `blake3` (content hashing) and `serde_json` (ffprobe output).

```
src/
  main.rs               window setup
  app.rs                top-level state: start screen ↔ project screen, status bar
  project.rs            on-disk layout, SQLite schema, queries
  import.rs             background import job: hash → dedupe → decode → thumbnail → copy
  media.rs              image loading with EXIF orientation, thumbnails
  editor.rs             pure box-editing logic (create/select/move/resize/relabel)
  ffmpeg.rs             ffmpeg/ffprobe discovery, frame timestamps, raw frame streams
  video.rs              background frame-serving worker with cache
  previews.rs           background thumbnails of labeled video frames
  cut.rs                cutting parts out of videos without re-encoding
  export.rs             YOLO export and train/val split
  ui/
    start.rs            new/open project
    manager.rs          media grid, tabs, filters, jobs, context menu
    review.rs           review tab: labeled photos and frames with boxes
    thumbs.rs           thumbnail textures and grid layout
    canvas.rs           image view: zoom/pan, drawing, input → editor ops
    photo_labeler.rs    photo queue / single-photo mode
    video_labeler.rs    playback, timeline, per-frame labeling
    dialogs.rs          labels and export dialogs
```

### Storage

SQLite tables: `meta`, `labels(class_index, name)`, `media` (kind, original name, stored name, content hash, size, frame count, per-frame timestamps), `labeled_frames(media_id, frame_index)`, `boxes` and `crops(media_id, start_frame, normalized rectangle or NULL)`. Each `crops` row starts an interval that lasts until the next row of the same media; NULL means "no crop from here". Photos use frame 0 only. The schema version is kept in `PRAGMA user_version`. Older projects (version 1 without crops, version 2 with one crop per media) are upgraded to version 3 automatically when opened. A version 2 crop becomes a crop from frame 0. A photo is "labeled" when it has a row in `labeled_frames`, and a video when it has at least one. That's why an empty labeled frame still counts. Box coordinates are stored normalized to 0–1, so they don't depend on display size or zoom. Saving a frame replaces its boxes in a single transaction. Background jobs open their own connections (WAL mode).

### Import and deduplication

Every file is hashed with BLAKE3. A file is skipped if its hash is already in the project or appeared earlier in the same batch. Photos are decoded with their EXIF orientation applied. For videos, `ffprobe` lists the packet timestamps of the first video stream, which become a sorted list of frame times. The first frame is decoded for the thumbnail. If a step fails, any partly written files are removed and the error goes into the summary.

### Box editing

`editor.rs` holds all interaction rules as plain functions on normalized coordinates, and they are unit-tested:
- The label chosen with a number key applies to the next box only.
- Clicking where boxes overlap selects the smallest one.
- Moved boxes stay inside the image.
- Resizing past the opposite edge flips the box instead of inverting it.
- A box must be at least 1 px in size.

The crop tool (`CropEditor`) reuses the same handle and resize rules for its single rectangle. `CropTrack` holds the crop intervals of a media item and implements drawing (starts at the current frame), editing (whole interval), split, end and whole-video rules.

`ui/canvas.rs` only converts between screen and image coordinates and turns mouse and keyboard input into editor calls. With a crop, it draws a grayscale copy of the image and the color image only inside the crop. For photos, the grayscale copy is made once when a crop is first shown. For videos, the player worker makes it next to each delivered frame, only while the video has a crop.

### Frame-accurate video

ffmpeg runs as a child process (with no console window on Windows) that streams raw RGBA frames through a pipe. To start at frame *n*, it seeks to the midpoint between the timestamps of frames *n−1* and *n*. ffmpeg's accurate seeking then makes frame *n* the first frame it outputs. A test with a B-frame H.264 clip checks this against sequential decoding.

`video.rs` runs a worker thread that always serves the most recently requested frame:
- It keeps a cache of recent frames (up to 256 MiB) so stepping backwards is instant.
- For short forward jumps it keeps reading the stream it already has.
- For longer jumps it restarts the stream, starting a few frames early so the cache fills up behind the target.

During playback, the frame to show is the last one whose timestamp is ≤ elapsed time × speed.

### Cutting videos

`cut.rs` copies the compressed packets of the kept frames unchanged. `ffprobe` lists all packets in storage order, which differs from the display order when the video has B-frames. A removed part can start only where exactly the earlier frames are stored in front of it, and can end only at a key frame that no earlier-shown frame follows. Marked parts are shrunk to such places, never enlarged. ffmpeg then drops the packets by number (`noise` bitstream filter) and closes the gaps in time (`setts`).

Labels are moved by frame number, so the new file is accepted only if its frame count and timestamps are exactly the planned ones. The database is switched to the new file in one transaction, and only then is the old file deleted. If anything fails before that, the project stays as it was.

### Export

All labeled photos and frames are collected from the database. Each one goes to val if `blake3("p:<hash>")` (or `"v:<hash>:<frame>"` for video frames) maps to a number below the validation fraction, otherwise to train. The fixup rules then make sure train and val are both non-empty. Before that, images whose crop (snapped to whole pixels) doesn't contain all their boxes, with half a pixel tolerance, are set aside and reported. For the others, box coordinates are re-normalized to the crop. Video frames are extracted in ascending order, reusing one ffmpeg stream per video wherever possible. `data.yaml` lists the absolute export path, the class count and the class names (quoted).

### Tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

The tests cover:
- project create/open and save/delete
- import deduplication and failure cleanup
- the box editor rules
- ffprobe timestamps and frame-exact seeking, using a video generated with ffmpeg (these tests are skipped if ffmpeg isn't installed)
- the train/val split and end-to-end export of photos and video frames
- previews of labeled video frames
- cutting videos: every remaining frame, label and crop is compared with the original

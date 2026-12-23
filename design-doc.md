# simple labeler design doc

Task of this design doc is to describe how simple labeler should function and look like to the coding agent, along with problems it should solve and general comments

### What is simple labeler

Simple labeler should be simple GUI tool for labeling photos and videos and export result to the YOLO dataset for model training.

### What problem does it solve

There are a lot of open and closed source labeling tools. Almost all of them have required features, but overall these instruments either are not convenient to use, or have to much integrations or not needed features (like integrated huggingface) or complicated installation process, or inconvenient labeling process, or cloud integration. This tool should be simple, comfortable to use, minimalistic and easy to install.

### How should it work in general

1. User creates project
2. User uploads photos and videos to the project
3. User exports project to YOLO dataset

### Features

1. Projects should keep track of uploaded media and only export what is needed
2. Seamless labeling processing for both photos and videos.
3. Exported dataset should automatically be divided into training and validating parts per YOLO specification

### Project setup

Project is set up with these parameters:

1. Project name
2. Project location on disk
3. List of project labels (minimum 1)

When creating project, folder with &lt;project name&gt; is created in the location selected. This folder should contain all project files (copies of uploaded media, exported dataset, databases to keep track of files and other metadata)

### Photo labeling

1. User uploads photos or folder with photos to the project
2. If duplicates found (either in uploaded, or between uploaded and already labeled) warning displayed with file names and duplicates removed (if user trying to upload duplicate, then already labeled media stays)
3. All photos should be displayed as previews in the interface. Labeled should have mark that media is already labeled. Interface must have options to filter labeled and not-labeled media
4. "start labeling" button starts labeling process for every non-labeled photos. On press, labeling interface displayed with photo and numbered labels list. To add label user press first label number, then drag mouse with RMB pressed to add labeled sector on the image. If no number was pressed, then first label is used. User can move labeled area by dragging it by mouse with LMB pressed. Single click on labeled area selects it and makes editable: dragging corners or sides with LMB pressed changes size, pressing "del" deletes area and pressing "esc" deselects it. On "Ctrl+S" press photo is marked as labeled, labeling data is saved and next photo is displayed for labeling.
5. In photos manager interface if user double clicks on already labeled photo, it should open it in labeling interface and allow to edit labeling data for this photo

### Video labeling

1. User uploads video in the project (for now let's support only mp4)
2. Like photos, videos are displayed it video manager interface as previews with "labeled" marks for already labeled videos and same filters as in the photos manager.
3. Unlike photos manager, there's no "start labeling" button, videos must be opened in labeled interface manually
4. Double click on the video file opens it in the video labeling interface
5. Video labeling interface displays current frame and video controls on the bottom. USer can play video with different speed, pause, unpause, view frame by frame
6. on pause, user can label current frame like in the photo labeling interface. When labeled (with areas, or empty with just "Ctrl+S" pressed) frame should considered labeled and displayed with labeling data when viewing in video interface. If one frame is labeled, whole video is considered labeled..

### Export

When user exports projects, it should collect all labeled media and export in YOLO format with automatically splitting between training and validating datasets.

### Tech stack

Use Rust, ideally tool should be compiled to single binary. Mac and Linux support are optional at this stage, but should be considered for the future.

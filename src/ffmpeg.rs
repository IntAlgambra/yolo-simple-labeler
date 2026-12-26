//! External ffmpeg/ffprobe process wrappers.

use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use anyhow::{Context as _, Result, anyhow, bail};
use image::DynamicImage;
use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct Ffmpeg {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
}

fn command(bin: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c.stdin(Stdio::null());
    c
}

/// Run to completion; non-zero exit becomes an error carrying stderr.
fn run(mut c: Command) -> Result<Vec<u8>> {
    let out = c.output().context("Failed to start ffmpeg")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn works(bin: &Path) -> bool {
    let mut c = command(bin);
    c.arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c.status().is_ok_and(|s| s.success())
}

fn find(name: &str) -> Option<PathBuf> {
    let local = std::env::current_exe().ok().and_then(|e| {
        e.parent()
            .map(|d| d.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
    });
    local
        .into_iter()
        .chain([PathBuf::from(name)])
        .find(|p| works(p))
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    packets: Vec<ProbePacket>,
    #[serde(default)]
    streams: Vec<Stream>,
    format: Option<Format>,
}

#[derive(Deserialize)]
struct ProbePacket {
    pts: Option<i64>,
    #[serde(default)]
    flags: String,
}

#[derive(Deserialize)]
struct Stream {
    time_base: String,
}

#[derive(Deserialize)]
struct Format {
    start_time: Option<String>,
}

/// One compressed frame.
pub struct Packet {
    pub pts: i64,
    pub key: bool,
    /// Only needed for decoding, not shown.
    pub discard: bool,
}

/// The compressed frames of a video in storage order.
pub struct Packets {
    pub list: Vec<Packet>,
    /// Unit of `pts` in seconds, as a fraction.
    pub time_base: (i64, i64),
    /// Start time of the file in seconds.
    pub start: f64,
}

impl Packets {
    /// Presentation-order frame times in seconds relative to the file start.
    fn frame_times(&self) -> Result<Vec<f64>> {
        let (num, den) = self.time_base;
        let mut times: Vec<f64> = self
            .list
            .iter()
            .filter(|p| !p.discard)
            .map(|p| p.pts as f64 * num as f64 / den as f64 - self.start)
            .collect();
        if times.is_empty() {
            bail!("No video frames found");
        }
        times.sort_by(f64::total_cmp);
        Ok(times)
    }
}

fn packets_from_probe(json: &[u8]) -> Result<Packets> {
    let probe: Probe = serde_json::from_slice(json).context("Parsing ffprobe output")?;
    let tb = &probe
        .streams
        .first()
        .ok_or_else(|| anyhow!("No video stream found"))?
        .time_base;
    let time_base = tb
        .split_once('/')
        .and_then(|(n, d)| Some((n.parse().ok()?, d.parse().ok()?)))
        .ok_or_else(|| anyhow!("Bad time base {tb}"))?;
    let start = probe
        .format
        .and_then(|f| f.start_time)
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let list = probe
        .packets
        .iter()
        .map(|p| Packet {
            pts: p.pts.unwrap_or(0),
            key: p.flags.contains('K'),
            discard: p.pts.is_none() || p.flags.contains('D'),
        })
        .collect();
    Ok(Packets {
        list,
        time_base,
        start,
    })
}

impl Ffmpeg {
    /// Find ffmpeg and ffprobe next to the executable or on PATH.
    pub fn locate() -> Option<Ffmpeg> {
        Some(Ffmpeg {
            ffmpeg: find("ffmpeg")?,
            ffprobe: find("ffprobe")?,
        })
    }

    /// Presentation-order frame times in seconds relative to the file start.
    pub fn probe_frames(&self, path: &Path) -> Result<Vec<f64>> {
        self.probe_packets(path)?.frame_times()
    }

    pub fn probe_packets(&self, path: &Path) -> Result<Packets> {
        let mut c = command(&self.ffprobe);
        c.args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts,flags:stream=time_base:format=start_time",
            "-of",
            "json",
        ])
        .arg(path);
        packets_from_probe(&run(c)?)
    }

    /// Copy the video stream without re-encoding, passing its packets through the
    /// bitstream filters `filter`. Sound is left out.
    pub fn copy_video(&self, src: &Path, dest: &Path, filter: &str) -> Result<()> {
        let mut c = command(&self.ffmpeg);
        c.args(["-v", "error", "-nostdin", "-y", "-i"])
            .arg(src)
            .args(["-map", "0:v:0", "-c", "copy", "-bsf:v", filter])
            .arg(dest);
        run(c)?;
        Ok(())
    }

    pub fn first_frame(&self, path: &Path) -> Result<DynamicImage> {
        let mut c = command(&self.ffmpeg);
        c.args(["-v", "error", "-nostdin", "-i"]).arg(path).args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-c:v",
            "png",
            "-",
        ]);
        let png = run(c)?;
        Ok(image::load_from_memory(&png)?)
    }
}

/// Forward distance `FrameReader` covers by reading on instead of re-seeking.
const MAX_READ_AHEAD: usize = 300;

/// Single frames of one video; fastest when they are read in ascending order.
pub struct FrameReader {
    ff: Ffmpeg,
    path: PathBuf,
    times: Vec<f64>,
    stream: Option<FrameStream>,
    /// Last frame read, always RGBA8.
    image: DynamicImage,
}

impl FrameReader {
    pub fn new(ff: Ffmpeg, path: PathBuf, times: Vec<f64>, w: u32, h: u32) -> Self {
        Self {
            ff,
            path,
            times,
            stream: None,
            image: DynamicImage::new_rgba8(w, h),
        }
    }

    pub fn read(&mut self, target: usize) -> Result<&DynamicImage> {
        if target >= self.times.len() {
            bail!("Frame {} is out of range", target + 1);
        }
        let (w, h) = (self.image.width(), self.image.height());
        let mut stream = match self.stream.take() {
            Some(s) if s.next_frame <= target && target - s.next_frame <= MAX_READ_AHEAD => s,
            _ => FrameStream::start(&self.ff, &self.path, &self.times, target, w, h)?,
        };
        let pixels = self.image.as_mut_rgba8().unwrap();
        while stream.next_frame <= target {
            if !stream.read_into(pixels)? {
                bail!("Frame {} could not be decoded", target + 1);
            }
        }
        self.stream = Some(stream);
        Ok(&self.image)
    }
}

/// Raw RGBA frames decoded sequentially starting at a given frame index.
pub struct FrameStream {
    child: Child,
    out: BufReader<ChildStdout>,
    pub next_frame: usize,
    frame_len: usize,
}

impl FrameStream {
    pub fn start(
        ff: &Ffmpeg,
        path: &Path,
        times: &[f64],
        from: usize,
        w: u32,
        h: u32,
    ) -> Result<Self> {
        let mut c = command(&ff.ffmpeg);
        c.args(["-v", "error", "-nostdin"]);
        if from > 0 {
            // Midpoint between neighbours: accurate seek trims exactly to frame `from`.
            let t = (times[from - 1] + times[from]) / 2.0;
            c.arg("-ss").arg(format!("{t:.6}"));
        }
        c.arg("-i").arg(path).args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ]);
        c.stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = c.spawn().context("Failed to start ffmpeg")?;
        let out = BufReader::with_capacity(1 << 20, child.stdout.take().unwrap());
        Ok(FrameStream {
            child,
            out,
            next_frame: from,
            frame_len: w as usize * h as usize * 4,
        })
    }

    /// Read the next frame into `out` (exactly one frame long); `false` at end of stream.
    pub fn read_into(&mut self, out: &mut [u8]) -> Result<bool> {
        assert_eq!(out.len(), self.frame_len, "frame buffer size");
        let mut filled = 0;
        while filled < self.frame_len {
            match self.out.read(&mut out[filled..]) {
                Ok(0) if filled == 0 => return Ok(false),
                Ok(0) => bail!("Video stream ended mid-frame"),
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.next_frame += 1;
        Ok(true)
    }
}

impl Drop for FrameStream {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 30-frame 64x48 H.264 clip with B-frames; frame n has brightness 16+7n.
    pub fn ramp_fixture(ff: &Ffmpeg, dir: &Path) -> PathBuf {
        let out = dir.join("ramp.mp4");
        let mut c = command(&ff.ffmpeg);
        c.args([
            "-v",
            "error",
            "-nostdin",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=64x48:r=10:d=3,geq=lum='16+N*7':cb=128:cr=128",
            "-c:v",
            "libx264",
            "-profile:v",
            "high",
            "-bf",
            "3",
            "-g",
            "10",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&out);
        run(c).unwrap();
        out
    }

    /// `src` from frame 6 on, copied without re-encoding and with a sound track added.
    /// The file still has frames 0-5, hidden by an edit list.
    pub fn trimmed_fixture(ff: &Ffmpeg, src: &Path, dir: &Path) -> PathBuf {
        let out = dir.join("trimmed.mp4");
        let mut c = command(&ff.ffmpeg);
        c.args(["-v", "error", "-nostdin", "-ss", "0.55", "-i"])
            .arg(src)
            .args(["-f", "lavfi", "-i", "sine=d=2.4"])
            .args(["-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac"])
            .arg(&out);
        run(c).unwrap();
        out
    }

    fn mean_r(rgba: &[u8]) -> f64 {
        let px = rgba.as_chunks::<4>().0;
        px.iter().map(|p| p[0] as f64).sum::<f64>() / px.len() as f64
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (*x as f64 - *y as f64).abs())
            .sum::<f64>()
            / a.len() as f64
    }

    #[test]
    fn probe_parses_and_drops_discarded() {
        let json = br#"{"packets":[{"pts":2048,"flags":"___"},{"pts":0,"flags":"K__"},
            {"pts":1024,"flags":"_D_"},{"flags":"___"}],
            "streams":[{"time_base":"1/1024"}],"format":{"start_time":"0.500000"}}"#;
        let times = |json| packets_from_probe(json).and_then(|p| p.frame_times());
        assert_eq!(times(json).unwrap(), vec![-0.5, 1.5]);
        let empty = br#"{"packets":[],"streams":[{"time_base":"1/10"}]}"#;
        assert_eq!(
            times(empty).unwrap_err().to_string(),
            "No video frames found"
        );
    }

    #[test]
    fn seek_lands_on_exact_frame() {
        let Some(ff) = Ffmpeg::locate() else {
            eprintln!("ffmpeg not found; skipping");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = ramp_fixture(&ff, dir.path());
        let times = ff.probe_frames(&path).unwrap();
        assert_eq!(times.len(), 30);
        assert!(times.windows(2).all(|w| w[0] < w[1]));
        let first = ff.first_frame(&path).unwrap();
        assert_eq!((first.width(), first.height()), (64, 48));

        let mut seq = Vec::new();
        let mut s = FrameStream::start(&ff, &path, &times, 0, 64, 48).unwrap();
        let mut buf = vec![0; 64 * 48 * 4];
        while s.read_into(&mut buf).unwrap() {
            seq.push(buf.clone());
        }
        assert_eq!(seq.len(), 30);
        assert!(seq.windows(2).all(|w| mean_r(&w[0]) < mean_r(&w[1])));

        for p in [0, 1, 9, 10, 11, 15, 29] {
            let mut s = FrameStream::start(&ff, &path, &times, p, 64, 48).unwrap();
            assert!(s.read_into(&mut buf).unwrap());
            assert_eq!(s.next_frame, p + 1);
            let d = mean_abs_diff(&buf, &seq[p]);
            assert!(d < 1.0, "frame {p}: mean abs diff {d}");
        }
    }
}

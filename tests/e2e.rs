//! End-to-end tests: the real binary and a real ffmpeg, on clips generated on the spot.
//!
//! They are left out of a plain `cargo test` because they need an ffmpeg with libsvtav1,
//! libvmaf, libx264 and libx265 (`AV1OPT_FFMPEG` / `AV1OPT_FFPROBE`, else the ones in the
//! path). Run them with:
//!
//!     cargo test --test e2e -- --ignored
//!
//! Every test has its own folders for videos, outputs, history and caches below the target
//! folder, so nothing of the user's is read or written.

#[cfg(feature = "ui")]
mod common;

use serde_json::Value;
#[cfg(feature = "stop-points")]
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn ffmpeg_bin() -> String {
    std::env::var("AV1OPT_FFMPEG").unwrap_or_else(|_| "ffmpeg".into())
}

fn ffprobe_bin() -> String {
    std::env::var("AV1OPT_FFPROBE").unwrap_or_else(|_| "ffprobe".into())
}

/// Quick settings: the tests are about what comes out, not how well it is compressed.
const FAST: [&str; 6] = ["--preset", "10", "--samples", "2", "--sample-secs", "2"];

struct Case {
    dir: PathBuf,
}

struct Run {
    code: Option<i32>,
    err: String,
}

/// An av1opt a test started and talks to while it runs. However the test ends, it is stopped
/// then: one left behind by a failed assert would go on encoding. Asked first, as Ctrl-C asks,
/// so that it stops its ffmpeg too.
struct Running(std::process::Child);

impl std::ops::Deref for Running {
    type Target = std::process::Child;
    fn deref(&self) -> &std::process::Child {
        &self.0
    }
}

impl std::ops::DerefMut for Running {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.0
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(None)) {
            return;
        }
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let asked = std::time::Instant::now();
        while matches!(self.0.try_wait(), Ok(None)) && asked.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Run {
    fn ok(&self) -> &Run {
        assert_eq!(self.code, Some(0), "av1opt failed:\n{}", self.err);
        self
    }

    fn has(&self, text: &str) -> &Run {
        assert!(self.err.contains(text), "expected {text:?} in:\n{}", self.err);
        self
    }

    fn lacks(&self, text: &str) -> &Run {
        assert!(!self.err.contains(text), "did not expect {text:?} in:\n{}", self.err);
        self
    }
}

impl Case {
    fn new(name: &str) -> Case {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("e2e-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["data/av1opt", "cache", "videos", "out"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        Case { dir }
    }

    fn videos(&self) -> PathBuf {
        self.dir.join("videos")
    }

    fn out(&self) -> PathBuf {
        self.dir.join("out")
    }

    /// Runs ffmpeg in the videos folder (relative names land there).
    fn ffmpeg(&self, args: &[&str]) {
        let o = Command::new(ffmpeg_bin())
            .current_dir(self.videos())
            .args(["-v", "error", "-nostdin", "-y"])
            .args(args)
            .output()
            .expect("run ffmpeg");
        assert!(o.status.success(), "ffmpeg {args:?} failed:\n{}", String::from_utf8_lossy(&o.stderr));
    }

    /// An H.264 + AAC clip of moving test patterns: `secs` long, 24 fps.
    fn clip(&self, name: &str, size: &str, secs: u32) -> PathBuf {
        let (v, a) = (format!("testsrc2=s={size}:r=24:d={secs}"), format!("sine=f=440:d={secs}"));
        self.ffmpeg(&[
            "-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", &a, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "64k", "-shortest", name,
        ]);
        self.videos().join(name)
    }

    /// 24 s of four very different scenes, 640x360: enough work to stop an encode midway.
    fn scenes_clip(&self, name: &str) -> PathBuf {
        scenes_clip(&self.videos(), name);
        self.videos().join(name)
    }

    fn command(&self) -> Command {
        // A home of its own, so that nothing av1opt finds there by default is the user's.
        std::fs::create_dir_all(self.dir.join("home")).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_av1opt"));
        c.current_dir(&self.dir)
            .env("HOME", self.dir.join("home"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env("AV1OPT_HISTORY", self.dir.join("data/av1opt/history.jsonl"))
            .env("AV1OPT_FFMPEG", ffmpeg_bin())
            .env("AV1OPT_FFPROBE", ffprobe_bin())
            .stdin(Stdio::null());
        c
    }

    fn av1opt<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Run {
        let o = self.command().args(args).output().expect("run av1opt");
        Run { code: o.status.code(), err: format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)) }
    }

    /// `av1opt encode` with the quick settings, into `out`.
    fn encode(&self, inputs: &[&Path], extra: &[&str]) -> Run {
        self.encode_into(&self.out(), inputs, extra)
    }

    fn encode_into(&self, out: &Path, inputs: &[&Path], extra: &[&str]) -> Run {
        let mut args: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), out.into()];
        args.extend(FAST.iter().map(Into::into));
        args.extend(extra.iter().map(Into::into));
        args.extend(inputs.iter().map(Into::into));
        self.av1opt(&args)
    }

    fn report(&self, stem: &str) -> Value {
        self.report_in(&self.out(), stem)
    }

    fn report_in(&self, out: &Path, stem: &str) -> Value {
        let p = out.join(format!("{stem}.av1opt.json"));
        serde_json::from_slice(&std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
    }

    /// Names in the output folder, sorted.
    fn outputs(&self) -> Vec<String> {
        self.outputs_in(&self.out())
    }

    fn outputs_in(&self, dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
}

fn scenes_clip(dir: &Path, name: &str) {
    let o = Command::new(ffmpeg_bin())
        .current_dir(dir)
        .args(["-v", "error", "-nostdin", "-y"])
        // Two samples of 2 s lie at 5.5 s and 16.5 s of these 24: each wholly inside one scene,
        // the second and the third, which score far apart.
        .args(["-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=5", "-f", "lavfi", "-i", "mandelbrot=s=640x360:r=24,trim=duration=7"])
        // Seeded: these two draw at random otherwise, and a test must see the same clip twice.
        .args(["-f", "lavfi", "-i", "sierpinski=s=640x360:r=24:seed=1,trim=duration=7"])
        .args(["-f", "lavfi", "-i", "life=s=640x360:r=24:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=5"])
        .args(["-f", "lavfi", "-i", "sine=f=440:d=24"])
        .args(["-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[3:v]format=yuv420p[d];[a][b][c][d]concat=n=4:v=1:a=0[v]"])
        .args(["-map", "[v]", "-map", "4:a", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "aac", "-b:a", "64k", "-bitexact", "-fflags", "+bitexact", name])
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// Running ffmpeg processes whose command line names something under `dir`, each with its
/// state letter (`R` running, `S` sleeping, `T` stopped).
fn ffmpegs_under(dir: &Path) -> Vec<(u32, char)> {
    let needle = dir.to_string_lossy().into_owned();
    let mut found = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) else { continue };
        if comm.trim() != "ffmpeg" {
            continue;
        }
        let cmdline = std::fs::read(e.path().join("cmdline")).unwrap_or_default();
        if !String::from_utf8_lossy(&cmdline).contains(&needle) {
            continue;
        }
        let stat = std::fs::read_to_string(e.path().join("stat")).unwrap_or_default();
        if let Some(state) = stat.rsplit(')').next().and_then(|rest| rest.trim().chars().next()) {
            found.push((pid, state));
        }
    }
    found
}

/// Waits for `done` to hold, looking every 50 ms; fails after `secs`.
fn wait_until(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let t = std::time::Instant::now();
    while !done() {
        assert!(t.elapsed().as_secs() < secs, "gave up waiting for {what} after {secs} s");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Entries of `dir` whose name starts with `prefix`.
fn entries(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(prefix))).collect()
}

fn ffprobe(args: &[&str], path: &Path) -> String {
    let o = Command::new(ffprobe_bin()).args(["-v", "error"]).args(args).arg(path).output().expect("run ffprobe");
    assert!(o.status.success(), "ffprobe {} failed:\n{}", path.display(), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Streams, container and chapters as ffprobe reports them.
fn probe(path: &Path) -> Value {
    serde_json::from_str(&ffprobe(&["-show_streams", "-show_format", "-show_chapters", "-of", "json"], path)).unwrap()
}

fn streams<'a>(p: &'a Value, kind: &str) -> Vec<&'a Value> {
    p["streams"].as_array().unwrap().iter().filter(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1).collect()
}

/// Frames in the first video stream, counted by decoding.
fn frames(path: &Path) -> u64 {
    let out = ffprobe(&["-select_streams", "v:0", "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"], path);
    out.trim().trim_end_matches(',').parse().unwrap_or_else(|_| panic!("frame count of {}: {out:?}", path.display()))
}

fn duration(path: &Path) -> f64 {
    probe(path)["format"]["duration"].as_str().and_then(|d| d.parse().ok()).unwrap_or_else(|| panic!("no duration: {}", path.display()))
}

/// A fingerprint of a stream's packets: equal for a stream that was copied, not re-encoded.
fn packets_md5(path: &Path, stream: &str) -> String {
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", stream, "-c", "copy", "-f", "md5", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Mean PSNR between frames of `out` and frames of `src`, paired in order. `pick_out` and
/// `pick_src` are ffmpeg `select` expressions on the frame number `n` ("1" takes all).
/// (Both sides are renumbered in one time base: left in their own, the frame times round
/// differently and the filter pairs a frame with its neighbour.)
fn psnr(out: &Path, pick_out: &str, src: &Path, pick_src: &str) -> f64 {
    let graph = format!(
        "[0:v:0]select='{pick_out}',settb=1/24,setpts=N,format=yuv420p[d];[1:v:0]select='{pick_src}',settb=1/24,setpts=N,format=yuv420p[r];[d][r]psnr=shortest=1"
    );
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "info", "-nostdin", "-i"])
        .arg(out)
        .arg("-i")
        .arg(src)
        .args(["-lavfi", &graph, "-an", "-sn", "-f", "null", "-"])
        .output()
        .expect("run ffmpeg");
    let err = String::from_utf8_lossy(&o.stderr);
    let found = err.lines().filter(|l| l.contains("PSNR")).find_map(|l| l.split("average:").nth(1)?.split_whitespace().next()?.parse::<f64>().ok());
    found.unwrap_or_else(|| panic!("no PSNR in:\n{err}"))
}

/// The output's frames are the source's `kept` frames, in step: paired one off in either
/// direction they match far worse. `kept` is a `select` expression on the source's `n`.
fn assert_in_step(out: &Path, src: &Path, kept: &str) {
    let right = psnr(out, "1", src, kept);
    // One frame early, one frame late.
    let early = psnr(out, "gte(n,1)", src, kept);
    let late = psnr(out, "1", src, &format!("({kept})*gte(n,1)"));
    assert!(right > 28.0 && right > early + 3.0 && right > late + 3.0, "{}: PSNR in step {right:.1}, one early {early:.1}, one late {late:.1}", out.display());
}

fn tag<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    let tags = v["tags"].as_object()?;
    tags.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).and_then(|(_, v)| v.as_str())
}

fn mtime(path: &Path) -> std::time::SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_source_changed_during_its_encode_leaves_no_output() {
    let c = Case::new("source-changed");
    let src = c.clip("a.mp4", "320x180", 6);
    let mut child = c.command().arg("encode").arg("-o").arg(c.out()).args(FAST).arg(&src).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map(Running).unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut stderr, &mut text).unwrap();
        text
    });
    // The work folder appears once the encode is under way, and goes when it ends.
    let started = std::time::Instant::now();
    let working = || std::fs::read_dir(c.out()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".av1opt-tmp-"));
    while !working() {
        assert!(child.try_wait().unwrap().is_none(), "the encode ended before its work folder was seen");
        assert!(started.elapsed() < std::time::Duration::from_secs(120), "no work folder after two minutes");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // What a download going on does to a file allocated ahead: same size, other contents, a new
    // date. The last byte of this file is in a tag, so the clip still plays.
    let later = std::fs::metadata(&src).unwrap().modified().unwrap() + std::time::Duration::from_secs(5);
    let file = std::fs::File::options().read(true).write(true).open(&src).unwrap();
    {
        use std::os::unix::fs::FileExt;
        let end = file.metadata().unwrap().len() - 1;
        let mut last = [0u8];
        file.read_exact_at(&mut last, end).unwrap();
        file.write_all_at(&[last[0] ^ 1], end).unwrap();
    }
    file.set_modified(later).unwrap();
    let status = child.wait().unwrap();
    let err = reader.join().unwrap();
    assert!(!status.success(), "the encode was taken as good:\n{err}");
    assert!(err.contains("changed or went away while it was being encoded"), "{err}");
    assert!(!c.out().join("a.mp4").exists() && !c.out().join("a.av1opt.json").exists());
    // Left alone from here, the file encodes, and its report records the date it now has.
    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0, already done 0");
    let seconds = later.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(c.report("a")["source_mtime"].as_u64(), Some(seconds));
}

/// The scores a report's verification gave. A report without any was not verified, and every
/// test that looks at them would pass over an empty list.
fn verify_scores(report: &Value) -> Vec<f64> {
    let scores: Vec<f64> = report["verify_vmaf"].as_array().unwrap_or_else(|| panic!("no verify_vmaf: {report}")).iter().map(|v| v.as_f64().unwrap()).collect();
    assert!(!scores.is_empty(), "not verified: {report}");
    scores
}

/// The mean VMAF the trials (CRF, mean) give `crf`: one measured there, or the line between
/// the nearest measured either side. None where no trial is on one side of it.
fn expected_mean(trials: &[(f64, f64)], crf: f64) -> Option<f64> {
    if let Some(t) = trials.iter().find(|t| t.0 == crf) {
        return Some(t.1);
    }
    let below = trials.iter().filter(|t| t.0 < crf).max_by(|a, b| a.0.total_cmp(&b.0))?;
    let above = trials.iter().filter(|t| t.0 > crf).min_by(|a, b| a.0.total_cmp(&b.0))?;
    Some(below.1 + (above.1 - below.1) * (crf - below.0) / (above.0 - below.0))
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_video_is_encoded_checked_reported_and_not_done_twice() {
    let c = Case::new("whole");
    let src = c.clip("a.mp4", "320x180", 6);
    let before = std::fs::read(&src).unwrap();
    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0, already done 0");

    let out = c.out().join("a.mp4");
    let p = probe(&out);
    let v = streams(&p, "video");
    assert_eq!(v.len(), 1);
    assert_eq!((v[0]["codec_name"].as_str(), v[0]["width"].as_u64(), v[0]["height"].as_u64()), (Some("av1"), Some(320), Some(180)));
    assert_eq!(v[0]["pix_fmt"], "yuv420p10le");
    assert_eq!(frames(&out), frames(&src));
    assert_in_step(&out, &src, "1");
    assert!((duration(&out) - duration(&src)).abs() < 0.1);
    // AAC is copied, not encoded a second time.
    assert_eq!(streams(&p, "audio")[0]["codec_name"], "aac");
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&src, "0:a:0"));

    let r = c.report("a");
    assert_eq!(r["format"], 1);
    assert_eq!(r["mode"], "whole");
    assert_eq!(r["input"].as_str().map(Path::new), Some(std::fs::canonicalize(&src).unwrap().as_path()));
    assert_eq!(r["output_bytes"].as_u64(), Some(std::fs::metadata(&out).unwrap().len()));
    assert_eq!(r["source_bytes"].as_u64(), Some(before.len() as u64));
    let crf = r["crf"].as_f64().unwrap();
    assert!((20.0..=55.0).contains(&crf) && (crf * 4.0).fract() == 0.0, "crf {crf}");
    // The CRF the search chose meets the target by its trials (measured there, or read off
    // the line between the two either side of it), and the encode met it by its own measure.
    let trials: Vec<(f64, f64)> = r["search"].as_array().unwrap().iter().map(|t| (t["crf"].as_f64().unwrap(), t["mean_vmaf"].as_f64().unwrap())).collect();
    let first = r["first_crf"].as_f64().unwrap_or(crf);
    assert!(first >= crf, "{r}");
    let expected = expected_mean(&trials, first).unwrap_or_else(|| panic!("CRF {first} is not among or between the trials {trials:?}"));
    assert!(expected >= 92.95, "CRF {first} was expected to score {expected:.2}: {trials:?}");
    assert!(r["mean_vmaf"].as_f64().unwrap() >= 92.95, "{r}");
    // Verified, every score at or above the floor that verification holds the encode to.
    let floor = r["whole"]["floor"].as_f64().unwrap();
    assert!(verify_scores(&r).iter().all(|v| *v >= floor), "{r}");

    // Only the output, its report and the log are left; the source is untouched.
    assert_eq!(c.outputs(), ["a.av1opt.json", "a.mp4", "av1opt-log.tsv"]);
    assert_eq!(std::fs::read(&src).unwrap(), before);
    let history = std::fs::read_to_string(c.dir.join("data/av1opt/history.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 1, "{history}");

    // A second run finds it done and leaves it alone.
    let made = mtime(&out);
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    assert_eq!(mtime(&out), made);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn the_search_takes_many_short_clips_where_the_whole_video_is_checked() {
    let c = Case::new("samples");
    let src = c.clip("a.mp4", "320x180", 20);
    let run = |extra: &[&str]| {
        let mut args: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into(), "--preset".into(), "10".into(), "--overwrite".into()];
        args.extend(extra.iter().map(Into::into));
        args.push(src.clone().into());
        c.av1opt(&args)
    };
    // One pass, checked along its whole length: the search wants the mean, from one-second
    // clips, and a video this short is all of them.
    let r = run(&[]);
    r.ok().has("sample 1/20 at 0:00:00 (1s)").has("sample 20/20 at 0:00:19 (1s)").has("verifying: the whole video against its source").has("encoded 1,");
    assert_eq!(c.report("a")["mode"], "whole");
    // A search that has to mind the worst stretch (scenes may be encoded apart) keeps clips
    // long enough to score like one, as does a search told what clips to take.
    run(&["--scenes=auto"]).ok().has("sample 2/2 at").has("(4s)");
    run(&["--samples", "1"]).ok().has("sample 1/1 at").has("(4s)");
    run(&["--sample-secs", "2"]).ok().has("sample 5/5 at").has("(2s)");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn subtitles_chapters_and_languages_follow_the_container() {
    let c = Case::new("subs");
    c.clip("plain.mp4", "320x180", 6);
    std::fs::write(c.videos().join("subs.srt"), "1\n00:00:01,000 --> 00:00:02,500\nFirst line\n\n2\n00:00:03,000 --> 00:00:05,000\nSecond line\n").unwrap();
    let chapters = ";FFMETADATA1\ntitle=The Title\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=3000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=3000\nEND=6000\ntitle=Two\n";
    std::fs::write(c.videos().join("meta.txt"), chapters).unwrap();
    c.ffmpeg(&[
        "-i", "plain.mp4", "-i", "subs.srt", "-i", "meta.txt", "-map", "0", "-map", "1", "-map_metadata", "2", "-map_chapters", "2", "-c", "copy", "-c:s", "srt",
        "-metadata:s:a:0", "language=fre", "-metadata:s:a:0", "title=Commentary", "-metadata:s:s:0", "language=ger", "src.mkv",
    ]);
    let src = c.videos().join("src.mkv");

    let check = |out: &Path, sub_codec: &str| {
        let p = probe(out);
        let subs = streams(&p, "subtitle");
        assert_eq!(subs.len(), 1, "{}", out.display());
        assert_eq!(subs[0]["codec_name"], sub_codec);
        assert_eq!(tag(subs[0], "language"), Some("ger"));
        let audio = streams(&p, "audio");
        assert_eq!(tag(audio[0], "language"), Some("fre"));
        let chapters: Vec<&str> = p["chapters"].as_array().unwrap().iter().filter_map(|ch| tag(ch, "title")).collect();
        assert_eq!(chapters, ["One", "Two"]);
        assert_eq!(tag(&p["format"], "title"), Some("The Title"));
        // The subtitle lines are still there, at their times.
        let text = ffprobe(&["-select_streams", "s:0", "-show_entries", "packet=pts_time", "-of", "csv=p=0"], out);
        let times: Vec<f64> = text.lines().filter_map(|l| l.trim().trim_end_matches(',').parse().ok()).collect();
        assert!(times.iter().any(|t| (t - 1.0).abs() < 0.05) && times.iter().any(|t| (t - 3.0).abs() < 0.05), "{times:?}");
    };
    c.encode(&[&src], &["--container", "mkv"]).ok();
    check(&c.out().join("src.mkv"), "subrip");
    assert_eq!(tag(streams(&probe(&c.out().join("src.mkv")), "audio")[0], "title"), Some("Commentary"));

    let mp4 = c.dir.join("out-mp4");
    c.encode_into(&mp4, &[&src], &[]).ok();
    check(&mp4.join("src.mp4"), "mov_text");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn ten_bit_and_hdr_signalling_survive() {
    let c = Case::new("hdr");
    let x265 = |name: &str, extra: &[&str]| {
        let mut args = vec!["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=6", "-c:v", "libx265", "-preset", "ultrafast", "-crf", "14", "-pix_fmt", "yuv420p10le", "-tag:v", "hvc1"];
        args.extend(extra);
        args.push(name);
        c.ffmpeg(&args);
        c.videos().join(name)
    };
    let sdr = x265("sdr10.mp4", &["-x265-params", "log-level=error"]);
    // (`setparams`, because ffmpeg takes the colours from the frames, not from output options.)
    let pq = x265("pq.mp4", &[
        "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
        "-x265-params", "log-level=error:hdr10=1:repeat-headers=1:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,50):max-cll=1000,400",
    ]);
    let hlg = x265("hlg.mp4", &["-vf", "setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc", "-x265-params", "log-level=error"]);
    c.encode(&[&sdr, &pq, &hlg], &[]).ok().has("encoded 3,");

    let video = |name: &str| streams(&probe(&c.out().join(name)), "video")[0].clone();
    for name in ["sdr10.mp4", "pq.mp4", "hlg.mp4"] {
        let v = video(name);
        assert_eq!((v["codec_name"].as_str(), v["pix_fmt"].as_str()), (Some("av1"), Some("yuv420p10le")), "{name}");
        assert_eq!(frames(&c.out().join(name)), 144, "{name}");
    }
    let v = video("pq.mp4");
    assert_eq!((v["color_transfer"].as_str(), v["color_primaries"].as_str(), v["color_space"].as_str()), (Some("smpte2084"), Some("bt2020"), Some("bt2020nc")));
    let side = serde_json::to_string(&v["side_data_list"]).unwrap();
    assert!(side.contains("Mastering display metadata") && side.contains("Content light level metadata"), "{side}");
    assert!(side.contains("\"max_content\":1000") && side.contains("\"max_average\":400"), "{side}");
    assert!(side.contains("\"max_luminance\":\"10000000/10000\""), "{side}");
    let v = video("hlg.mp4");
    assert_eq!((v["color_transfer"].as_str(), v["color_primaries"].as_str()), (Some("arib-std-b67"), Some("bt2020")));
    // Nothing of the kind is made up for a plain 10-bit source.
    let v = video("sdr10.mp4");
    assert!(v["side_data_list"].is_null(), "{v}");
    assert_ne!(v["color_transfer"], "smpte2084");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1, libvmaf and libx265"]
fn an_hdr_video_keeps_its_mastering_data_when_scenes_are_asked_for() {
    let c = Case::new("hdr-scenes");
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x240:r=24:d=6", "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
        "-c:v", "libx265", "-preset", "ultrafast", "-crf", "14", "-pix_fmt", "yuv420p10le", "-tag:v", "hvc1",
        "-x265-params", "log-level=error:hdr10=1:repeat-headers=1:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400",
        "pq.mp4",
    ]);
    let src = c.videos().join("pq.mp4");
    for container in ["mp4", "mkv"] {
        let out = c.dir.join(format!("out-{container}"));
        c.encode_into(&out, &[&src], &["--scenes=always", "--min-savings", "0", "--container", container]).ok().has("encoded in one pass instead of per scene");
        let file = out.join(format!("pq.{container}"));
        let side = serde_json::to_string(&streams(&probe(&file), "video")[0]["side_data_list"]).unwrap();
        assert!(side.contains("Mastering display metadata") && side.contains("\"max_content\":1000") && side.contains("\"max_average\":400"), "{container}: {side}");
        assert_eq!(c.report_in(&out, "pq")["mode"], "whole");
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sound_tracks_are_copied_converted_or_shrunk() {
    let c = Case::new("audio");
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=6", "-f", "lavfi", "-i", "anoisesrc=d=6:c=pink:r=48000:a=0.3,aformat=channel_layouts=stereo",
        "-map", "0:v", "-map", "1:a", "-map", "1:a", "-map", "1:a", "-map", "1:a",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p",
        "-c:a:0", "aac", "-b:a:0", "96k", "-c:a:1", "ac3", "-b:a:1", "192k", "-c:a:2", "libmp3lame", "-b:a:2", "320k", "-c:a:3", "flac",
        "-metadata:s:a:0", "language=eng", "-metadata:s:a:1", "language=fre", "-metadata:s:a:2", "language=ger", "-metadata:s:a:3", "language=spa", "src.mkv",
    ]);
    let src = c.videos().join("src.mkv");
    let tracks = |out: &Path| -> Vec<(String, String)> {
        streams(&probe(out), "audio").iter().map(|a| (a["codec_name"].as_str().unwrap().to_string(), tag(a, "language").unwrap_or("").to_string())).collect()
    };
    let named = |list: &[(&str, &str)]| -> Vec<(String, String)> { list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect() };

    // Kept: AAC and MP3 as they are, the others become Opus. Order and languages stay.
    c.encode(&[&src], &["--container", "mkv"]).ok();
    let out = c.out().join("src.mkv");
    assert_eq!(tracks(&out), named(&[("aac", "eng"), ("opus", "fre"), ("mp3", "ger"), ("opus", "spa")]));
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&src, "0:a:0"));
    assert_eq!(packets_md5(&out, "0:a:2"), packets_md5(&src, "0:a:2"));

    // Shrunk: the 320 kbps MP3 goes too, the 96 kbps AAC stays, and the report says so.
    let lean = c.dir.join("out-shrink");
    c.encode_into(&lean, &[&src], &["--container", "mkv", "--audio", "shrink"]).ok();
    let out = lean.join("src.mkv");
    assert_eq!(tracks(&out), named(&[("aac", "eng"), ("opus", "fre"), ("opus", "ger"), ("opus", "spa")]));
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&src, "0:a:0"));
    let r: Value = serde_json::from_slice(&std::fs::read(lean.join("src.av1opt.json")).unwrap()).unwrap();
    let notes: Vec<&str> = r["notes"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    // (Only the sound's: what the check of the picture had to say is not this test's matter.)
    let sound: Vec<&str> = notes.into_iter().filter(|n| n.starts_with("audio ")).collect();
    assert_eq!(sound, ["audio 1: ac3 -> Opus 128 kbps", "audio 2: mp3 320 kbps -> Opus 96 kbps", "audio 3: flac -> Opus 128 kbps"]);
    // Every track still lasts as long as the video.
    for a in streams(&probe(&out), "audio") {
        let secs = tag(a, "DURATION").map(|d| d.split(':').fold(0.0, |acc, part| acc * 60.0 + part.parse::<f64>().unwrap_or(0.0))).unwrap_or(0.0);
        assert!((secs - 6.0).abs() < 0.15, "{a}");
    }
}

/// Energy of each channel of audio track `track`, second by second: `[second][channel]`.
fn channel_energy(path: &Path, track: usize, channels: usize) -> Vec<Vec<f64>> {
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", &format!("0:a:{track}"), "-ar", "48000", "-f", "f32le", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let samples: Vec<f32> = o.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    samples.chunks(48000 * channels).map(|second| (0..channels).map(|ch| second.iter().skip(ch).step_by(channels).map(|x| f64::from(*x).powi(2)).sum()).collect()).collect()
}

/// Second `k` of the clip sounds in channel `k` alone: one tone per channel, one after the other.
fn tone_per_channel(channels: usize, layout: &str, secs: u32) -> String {
    let tone = |k: usize| format!("if(between(t\\,{k}.1\\,{k}.9)\\,0.5*sin(2*PI*{}*t)\\,0)", if k == 3 && layout.contains("5.1") { 80 } else { 440 + 110 * k });
    format!("aevalsrc={}:c={layout}:s=48000:d={secs}", (0..channels).map(tone).collect::<Vec<_>>().join("|"))
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn surround_sound_libopus_would_refuse_keeps_every_channel_in_its_place() {
    let c = Case::new("surround");
    // ffmpeg's AC-3 decoder calls ordinary 5.1 "5.1(side)", which libopus refuses; 2.1 has
    // no Opus layout of three channels at all. (The low frequencies are a low tone.)
    let side = tone_per_channel(6, "5.1(side)", 8);
    let low = "aevalsrc=if(between(t\\,0.1\\,0.9)\\,0.5*sin(2*PI*440*t)\\,0)|if(between(t\\,1.1\\,1.9)\\,0.5*sin(2*PI*550*t)\\,0)|if(between(t\\,2.1\\,2.9)\\,0.5*sin(2*PI*60*t)\\,0):c=2.1:s=48000:d=8";
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=8", "-f", "lavfi", "-i", &side, "-f", "lavfi", "-i", low,
        "-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p",
        "-c:a:0", "ac3", "-b:a:0", "384k", "-c:a:1", "ac3", "src.mkv",
    ]);
    let src = c.videos().join("src.mkv");
    let layouts = |p: &Path| streams(&probe(p), "audio").iter().map(|a| a["channel_layout"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
    assert_eq!(layouts(&src), ["5.1(side)", "2.1"]);
    for container in ["mp4", "mkv"] {
        let out_dir = c.dir.join(format!("out-{container}"));
        c.encode_into(&out_dir, &[&src], &["--container", container]).ok();
        let out = out_dir.join(format!("src.{container}"));
        assert_eq!(layouts(&out), ["5.1", "5.1"], "{container}");
        let rep = c.report_in(&out_dir, "src");
        assert!(rep["notes"].to_string().contains("audio 0: ac3 -> Opus 384 kbps, 5.1(side) as 5.1"), "{rep}");
        assert!(rep["notes"].to_string().contains("audio 1: ac3 -> Opus 192 kbps, 2.1 as 5.1: its channels where they were, 3 silent"), "{rep}");
        // Each second's tone is in the channel it was in, and nowhere else to speak of.
        let (before, after) = (channel_energy(&src, 0, 6), channel_energy(&out, 0, 6));
        for k in 0..6 {
            let loudest = (0..6).max_by(|&a, &b| after[k][a].total_cmp(&after[k][b])).unwrap();
            assert_eq!(loudest, k, "{container}: second {k}: {:?}", after[k]);
            assert!((after[k][k] / before[k][k] - 1.0).abs() < 0.3, "{container}: channel {k} went from {} to {}", before[k][k], after[k][k]);
            assert!((0..6).filter(|&j| j != k).all(|j| after[k][j] < after[k][k] / 100.0), "{container}: second {k}: {:?}", after[k]);
        }
        // 2.1 in 5.1: left, right and low frequencies in theirs; centre and surrounds silent.
        let after = channel_energy(&out, 1, 6);
        for (k, place) in [(0, 0), (1, 1), (2, 3)] {
            let loudest = (0..6).max_by(|&a, &b| after[k][a].total_cmp(&after[k][b])).unwrap();
            assert_eq!(loudest, place, "{container}: second {k}: {:?}", after[k]);
        }
        assert!(after.iter().all(|second| [2, 4, 5].iter().all(|&j| second[j] < 1e-3)), "{container}: {after:?}");
    }
    // Channels Opus has no place for: kept as they are where the container holds them, and
    // refused before any encoding where it does not.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=4", "-f", "lavfi", "-i", "sine=d=4,aformat=channel_layouts=7.1(wide)",
        "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "pcm_s24le", "wide.mov"]);
    let wide = c.videos().join("wide.mov");
    let r = c.encode_into(&c.dir.join("wide-mp4"), &[&wide], &[]);
    r.has("audio 0 (pcm_s24le, 7.1(wide), 8 channels) cannot be kept").has("--container mkv keeps it as it is").has("failed 1");
    assert!(!r.err.contains("searching CRF"), "refused after the search:\n{}", r.err);
    c.encode_into(&c.dir.join("wide-mkv"), &[&wide], &["--container", "mkv"]).ok();
    let out = c.dir.join("wide-mkv/wide.mkv");
    assert_eq!(streams(&probe(&out), "audio")[0]["codec_name"], "pcm_s24le");
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&wide, "0:a:0"));
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn removed_sections_are_gone_to_the_frame() {
    let c = Case::new("remove");
    let src = c.clip("talk.mp4", "320x180", 10);
    assert_eq!(frames(&src), 240);
    // Out of order and overlapping: 2 s to 4 s and 8 s to the end go, 144 frames stay.
    c.encode(&[&src], &["--remove", "8-end", "--remove", "0:02-3.5", "--remove", "3-4"]).ok();
    let out = c.out().join("talk.mp4");
    assert_eq!(frames(&out), 144);
    assert_in_step(&out, &src, "lt(n,48)+between(n,96,191)");
    let p = probe(&out);
    assert!((duration(&out) - 6.0).abs() < 0.1, "{}", p["format"]);
    let a = streams(&p, "audio");
    assert_eq!(a[0]["codec_name"], "opus");
    assert!((a[0]["duration"].as_str().unwrap().parse::<f64>().unwrap() - 6.0).abs() < 0.1, "{}", a[0]);
    let r = c.report("talk");
    assert_eq!(r["removed"].as_array().map(Vec::len), Some(2), "{r}");

    // The same output is done; other sections for the same output are refused, not mixed up.
    c.encode(&[&src], &["--remove", "8-end", "--remove", "2-4"]).ok().has("already done 1");
    let r = c.encode(&[&src], &["--remove", "1-2"]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("other sections removed");
    // And two files at once are refused before anything is encoded.
    let other = c.clip("other.mp4", "320x180", 4);
    let r = c.encode(&[&src, &other], &["--remove", "1-2"]);
    assert_ne!(r.code, Some(0));
    r.has("--remove applies to one video");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sections_ending_between_two_frames_leave_the_rest_where_it_is_looked_for() {
    let c = Case::new("remove-between");
    let src = c.clip("talk.mp4", "320x180", 16);
    // Each kept part ends a millisecond after one of its frames, which is then shown for
    // nearly a whole frame more than the part lasts: four such parts put the last one
    // nearly four frames later than its place on the timeline, where the spot checks cut it.
    let r = c.encode(&[&src], &["--remove", "1.001-2", "--remove", "3.001-4", "--remove", "5.001-6", "--remove", "7.001-8"]);
    r.ok().has("encoded 1,");
    let out = c.out().join("talk.mp4");
    let kept = "lte(n,24)+between(n,48,72)+between(n,96,120)+between(n,144,168)+gte(n,192)";
    assert_eq!(frames(&out), 4 * 25 + 192);
    assert_in_step(&out, &src, kept);
    // The last part's first frame is where the timeline says, and so is its sound.
    let t = frame_times(&out);
    assert!((t[100] - 100.0 / 24.0).abs() < 0.002, "the last part starts at {:.4} s", t[100]);
    let a = streams(&probe(&out), "audio")[0]["duration"].as_str().unwrap().parse::<f64>().unwrap();
    assert!((a - 292.0 / 24.0).abs() < 0.03, "sound {a:.3} s, picture {:.3} s", 292.0 / 24.0);
    // The report holds the parts as they were cut, each ending with its last frame: the
    // page's Compare finds the source's frame for a moment of the output by them.
    let r = c.report("talk");
    let parts: Vec<(f64, f64)> = r["kept"].as_array().unwrap().iter().map(|p| (p[0].as_f64().unwrap(), p[1].as_f64().unwrap())).collect();
    let cut = [(0.0, 25.0 / 24.0), (2.0, 73.0 / 24.0), (4.0, 121.0 / 24.0), (6.0, 169.0 / 24.0), (8.0, 16.0)];
    assert_eq!(parts.len(), cut.len(), "{parts:?}");
    for (got, want) in parts.iter().zip(&cut) {
        assert!((got.0 - want.0).abs() < 1e-3 && (got.1 - want.1).abs() < 1e-3, "{parts:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sections_removed_from_a_held_frame_take_its_time_with_them() {
    let c = Case::new("remove-held");
    // Slides: 24 frames a second for 2 s, then one a second, then 24 again from 14 s.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=20", "-f", "lavfi", "-i", "sine=f=440:d=20", "-vf", "select='lt(n,48)+gte(n,336)+not(mod(n,24))'",
        "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "-shortest", "slides.mkv",
    ]);
    let src = c.videos().join("slides.mkv");
    let want = frame_times(&src);
    assert_eq!(want.len(), 204);
    // Each section lies inside the second a slide is shown: no frame goes, the slide is shown
    // 0.875 s less. The join used to show it its whole second and fill the sound with silence.
    // The samples miss the slides, which a high CRF leaves far below the floor (VMAF 78) and
    // only the spot checks see: a lower one keeps this about the cut.
    let r = c.encode(&[&src], &["--max-crf", "40", "--remove", "3.1-4", "--remove", "5.1-6", "--remove", "7.1-8"]);
    r.ok().has("encoded 1,");
    let out = c.out().join("slides.mp4");
    let got = frame_times(&out);
    assert_eq!(got.len(), want.len());
    // The source is taken for 24 frames a second, so each kept part ends where its last frame
    // does: 1/24 s past the section's start.
    let to_out = |t: f64| t - [(4.0, 0.875), (6.0, 1.75), (8.0, 2.625)].iter().filter(|(at, _)| t >= *at - 1e-6).map(|&(_, gone)| gone).fold(0.0, f64::max);
    let worst = got.iter().zip(&want).map(|(g, w)| (g - to_out(*w)).abs()).fold(0.0, f64::max);
    assert!(worst < 0.002, "a frame is {worst:.3} s from its place");
    assert_in_step(&out, &src, "1");
    assert!((duration(&out) - 17.4).abs() < 0.1, "{}", duration(&out));
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_recording_cut_between_its_frames_is_checked_against_the_same_frames() {
    let c = Case::new("remove-recording");
    // A screen recording: 30 frames a second, a third of that while little moves. Its frames
    // are on no grid the checks could put them on, so it is cut at the times given.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=30:d=14", "-f", "lavfi", "-i", "sine=f=440:d=14", "-vf", "select='lt(mod(n,20),10)+not(mod(n,3))'",
        "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "-shortest", "rec.mkv",
    ]);
    let src = c.videos().join("rec.mkv");
    let want = frame_times(&src);
    // The output's clip of the part after the first section used to start on the frame
    // before the source's, and the spot check read VMAF 81 for a stretch that scores 92.
    let r = c.encode(&[&src], &["--remove", "1.01-2.03", "--remove", "3.5-4.2"]);
    r.ok().has("encoded 1,");
    let out = c.out().join("rec.mp4");
    let kept: Vec<f64> = want.iter().copied().filter(|&t| t < 1.01 || (2.03..3.5).contains(&t) || t >= 4.2).collect();
    let got = frame_times(&out);
    assert_eq!(got.len(), kept.len());
    let to_out = |t: f64| t - if t >= 4.2 { 1.72 } else if t >= 2.03 { 1.02 } else { 0.0 };
    let worst = got.iter().zip(&kept).map(|(g, w)| (g - to_out(*w)).abs()).fold(0.0, f64::max);
    assert!(worst < 0.002, "a frame is {worst:.3} s from its place");
    assert_in_step(&out, &src, "lt(t,1.01)+gte(t,2.03)*lt(t,3.5)+gte(t,4.2)");
}

/// 24 s at 24 fps, 640x360, easy but for 12 s to 16 s, which a high CRF leaves far below the
/// floor, and with its frame number burned into each frame (see [`frame_numbers`]).
fn weak_numbered_clip(c: &Case, name: &str) -> PathBuf {
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=12", "-f", "lavfi", "-i", "life=s=640x360:r=24:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=4",
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=8", "-f", "lavfi", "-i", "sine=f=440:d=24", "-f", "lavfi", "-i", &format!("nullsrc=s=480x24:r=24:d=24,format=gray,geq=lum='{NUMBER_BITS}'"),
        "-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[a][b][c]concat=n=3:v=1:a=0[p];[4:v]format=yuv420p[n];[p][n]overlay=0:0:shortest=1[v]",
        "-map", "[v]", "-map", "3:a", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "aac", "-b:a", "64k", name,
    ]);
    c.videos().join(name)
}

/// The number of a frame, in twelve blocks 40 pixels wide along the top 24 lines: bright for a
/// one, dark for a nought, the lowest bit first.
const NUMBER_BITS: &str = "if(mod(floor(N/pow(2,floor(X/40))),2),235,16)";

/// The frame numbers burned into the first video stream of `path` by [`weak_numbered_clip`],
/// in the order the frames are shown.
fn frame_numbers(path: &Path) -> Vec<u32> {
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-vf", "crop=480:24:0:0,scale=12:1:flags=area,format=gray", "-fps_mode", "passthrough", "-f", "rawvideo", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    o.stdout.chunks(12).map(|bits| bits.iter().enumerate().filter(|(_, b)| **b > 125).map(|(k, _)| 1 << k).sum()).collect()
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_cut_video_whose_weak_stretch_the_samples_miss_is_repaired_frame_for_frame_across_the_join() {
    let c = Case::new("cut-repair");
    let clip = weak_numbered_clip(&c, "weak.mp4");
    assert_eq!(frame_numbers(&clip), (0..576).collect::<Vec<u32>>());
    // With names, a subtitle line, chapters and a cover, in Matroska, to see that the repaired
    // file keeps what the cut made of them.
    c.ffmpeg(&["-f", "lavfi", "-i", "color=c=blue:s=64x64", "-frames:v", "1", "cover.png"]);
    std::fs::write(c.videos().join("line.srt"), "1\n00:00:08,000 --> 00:00:09,000\nAfter the cut\n").unwrap();
    std::fs::write(c.videos().join("chapters.txt"), ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=8000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=8000\nEND=24000\ntitle=Two\n").unwrap();
    c.ffmpeg(&[
        "-i", "weak.mp4", "-i", "line.srt", "-f", "ffmetadata", "-i", "chapters.txt", "-map", "0", "-map", "1", "-map_chapters", "2", "-c", "copy",
        "-attach", "cover.png", "-metadata:s:t", "mimetype=image/png", "-metadata:s:t", "filename=cover.png",
        "-metadata:s:v:0", "title=Main picture", "-metadata:s:a:0", "title=Commentary", "-metadata:s:a:0", "language=fra", "-metadata:s:s:0", "language=eng", "weak.mkv",
    ]);
    let src = c.videos().join("weak.mkv");
    // 2 s to 6 s go, and the weak 4 s come at 8 s to 12 s of the output. The samples lie in
    // the easy parts, and a high CRF is chosen; a spot check found the weak stretch and threw
    // the encode away, where the video without the cut would have been repaired.
    for container in ["mp4", "mkv"] {
        let out_dir = c.dir.join(container);
        let r = c.encode_into(&out_dir, &[&src], &["--container", container, "--remove", "2-6"]);
        r.ok().has("verifying: the whole video against its source").has("encoding again:").has("whole video as kept:").lacks("spot check at");
        let out = out_dir.join(format!("weak.{container}"));
        let rep = c.report_in(&out_dir, "weak");
        let w = &rep["whole"];
        let stretches = w["stretches"].as_array().unwrap();
        // A group of pictures encoded again starts before the join at 2 s and goes on past it.
        assert!(stretches.iter().any(|st| st["start_secs"].as_f64().unwrap() < 2.0 && st["start_secs"].as_f64().unwrap() + st["secs"].as_f64().unwrap() > 2.0), "{rep}");
        assert!(w["lowest_vmaf"].as_f64().unwrap() >= 89.0 && w["lowest_before"].as_f64().unwrap() < 89.0, "{rep}");
        assert_eq!(rep["mean_vmaf"], w["mean_vmaf"]);
        assert_eq!(rep["removed"].as_array().map(Vec::len), Some(1), "{rep}");
        // Every frame the output shows is the one it should, in the stretch encoded again too.
        let want: Vec<u32> = (0..576).filter(|n| *n < 48 || *n >= 144).collect();
        assert_eq!(frame_numbers(&out), want, "{container}");
        assert_in_step(&out, &src, "lt(n,48)+gte(n,144)");
        // What the cut made of the rest stays: the sound as long as the picture, the names,
        // the line and the chapters moved by the 4 s that went.
        let p = probe(&out);
        let (v, a, s) = (streams(&p, "video")[0], streams(&p, "audio")[0], streams(&p, "subtitle")[0]);
        assert_eq!(a["codec_name"], "opus");
        assert!((duration(&out) - 20.0).abs() < 0.1, "{}", p["format"]);
        assert_eq!((track_name(v), track_name(a), tag(a, "language"), tag(s, "language")), (Some("Main picture"), Some("Commentary"), Some("fra"), Some("eng")), "{container}: {p}");
        assert_eq!(v["disposition"]["default"], 1, "{container}: {v}");
        // And no stream more than the cut made. Copied with the rest, the track an MP4 keeps
        // its chapters in came out a second time as a track of data, and the cover of a
        // Matroska file, an attachment, as a second video track.
        let count = |kind: &str, cover: i64| p["streams"].as_array().unwrap().iter().filter(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] == cover).count();
        assert_eq!((count("video", 0), count("video", 1), count("audio", 0), count("subtitle", 0), count("data", 0)), (1, 1, 1, 1, usize::from(container == "mp4")), "{container}: {p}");
        assert_eq!(p["streams"].as_array().unwrap().len(), if container == "mp4" { 5 } else { 4 }, "{container}: {p}");
        let chapters: Vec<(f64, String)> = p["chapters"].as_array().unwrap().iter().map(|ch| (ch["start_time"].as_str().unwrap().parse().unwrap(), tag(ch, "title").unwrap_or("").to_string())).collect();
        assert!(chapters.len() == 2 && (chapters[1].0 - 4.0).abs() < 0.05 && chapters[1].1 == "Two", "{container}: {chapters:?}");
        let line = Command::new(ffmpeg_bin()).args(["-v", "error", "-i"]).arg(&out).args(["-map", "0:s:0", "-f", "srt", "-"]).output().unwrap();
        assert!(String::from_utf8_lossy(&line.stdout).contains("00:00:04,000 --> 00:00:05,000"), "{container}: {}", String::from_utf8_lossy(&line.stdout));
        assert_eq!(c.outputs_in(&out_dir), ["av1opt-log.tsv", "weak.av1opt.json", &format!("weak.{container}")]);
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_variable_rate_video_cut_between_its_frames_is_repaired_frame_for_frame() {
    let c = Case::new("cut-repair-vfr");
    weak_numbered_clip(&c, "weak.mp4");
    // Every 20th frame left out, which leaves the frames at times of their own, and a cut that
    // starts and ends between two of them.
    c.ffmpeg(&["-i", "weak.mp4", "-vf", "select='mod(n,20)'", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "copy", "gaps.mkv"]);
    let src = c.videos().join("gaps.mkv");
    let r = c.encode(&[&src], &["--remove", "2.01-6.03"]);
    r.ok().has("verifying: the whole video against its source").has("encoding again:").lacks("spot check at");
    let out = c.out().join("gaps.mp4");
    let want: Vec<u32> = (0..576).filter(|n| n % 20 != 0 && (f64::from(*n) / 24.0 < 2.01 || f64::from(*n) / 24.0 >= 6.03)).collect();
    assert_eq!(frame_numbers(&out), want);
    // At the times the cut gave them, 4.02 s earlier after it (counted from the first, frame 1).
    let got = frame_times(&out);
    let at = |n: u32| f64::from(n) / 24.0 - if f64::from(n) / 24.0 >= 6.03 { 4.02 } else { 0.0 } - 1.0 / 24.0;
    let worst = got.iter().zip(&want).map(|(g, n)| (g - at(*n)).abs()).fold(0.0, f64::max);
    assert!(worst < 0.002, "a frame is {worst:.3} s from its place");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_cut_transport_stream_whose_sound_starts_first_is_repaired_from_the_frames_it_shows() {
    let c = Case::new("cut-repair-ts");
    weak_numbered_clip(&c, "weak.mp4");
    // As ffmpeg writes a transport stream, the sound starts 23 ms before the picture: more
    // than the quarter of a frame the kept parts are picked by. ffmpeg counts such a file's
    // time from the first packet of what it reads, and the check and the stretches encoded
    // again, which read the picture alone, took frame 48 for kept and frame 144 for removed.
    c.ffmpeg(&["-i", "weak.mp4", "-c", "copy", "weak.ts"]);
    let src = c.videos().join("weak.ts");
    let starts = |kind: &str| streams(&probe(&src), kind)[0]["start_time"].as_str().unwrap().parse::<f64>().unwrap();
    assert!(starts("video") - starts("audio") > 0.25 / 24.0, "sound at {}, picture at {}", starts("audio"), starts("video"));
    let r = c.encode(&[&src], &["--remove", "2-6"]);
    r.ok().has("verifying: the whole video against its source").has("encoding again:").lacks("spot check at");
    let out = c.out().join("weak.mp4");
    assert_eq!(frame_numbers(&out), (0..576).filter(|n| *n < 48 || *n >= 144).collect::<Vec<u32>>());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_cut_that_fails_a_spot_check_is_searched_and_encoded_again_with_its_sections_removed() {
    let c = Case::new("cut-again");
    weak_numbered_clip(&c, "weak.mp4");
    // Every sixth frame gone and the rest at their own times: more uneven steps than a video
    // scored along its whole length may have, so this one gets spot checks. The two samples
    // (from 5.4 s and from 16.1 s) miss the hard four seconds from 12 s, most of which lie in
    // the spot check from 12.95 s. A cut failed there, with nothing left to hold its CRF to
    // its worst stretch, where a video without sections removed is searched again.
    c.ffmpeg(&["-i", "weak.mp4", "-vf", "select='mod(n,6)'", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "-c:a", "copy", "uneven.mkv"]);
    let r = c.encode(&[&c.videos().join("uneven.mkv")], &["--remove", "20-20.5"]);
    r.ok().has("encoded 1,").has("spot checks instead of the whole video").has("a stretch the samples missed: searching again with it as a sample");
    let rep = c.report("uneven");
    assert!(rep["notes"].to_string().contains("encoded a second time, after a spot check at"), "{rep}");
    assert!(verify_scores(&rep).iter().all(|v| *v >= 89.0), "{rep}");
    let chosen = rep["crf"].as_f64().unwrap();
    assert!(chosen < rep["first_crf"].as_f64().unwrap(), "{rep}");
    // The second encode removed the section too.
    let out = c.out().join("uneven.mp4");
    assert_eq!(frame_numbers(&out), (0..576).filter(|n| n % 6 != 0 && !(480..492).contains(n)).collect::<Vec<u32>>());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_cut_video_that_needs_nothing_is_checked_whole_and_kept_as_encoded() {
    let c = Case::new("cut-whole");
    let src = c.clip("easy.mp4", "320x180", 16);
    // (The same file as before the whole check came to cuts, byte for byte: only the report
    // says more.)
    let r = c.encode(&[&src], &["--remove", "0-2", "--remove", "7-9"]);
    r.ok().has("verifying: the whole video against its source").has("whole video as kept:").lacks("encoding again:").lacks("encoded a second time").lacks("spot check at");
    let rep = c.report("easy");
    assert!(rep.get("first_crf").is_none(), "{rep}");
    let w = &rep["whole"];
    assert!(w["stretches"].as_array().unwrap().is_empty() && w.get("top_up").is_none_or(Value::is_null), "{rep}");
    assert!(w["mean_vmaf"].as_f64().unwrap() >= 93.0 - 0.05, "{rep}");
    assert_eq!(rep["verify_vmaf"].as_array().map(Vec::len), Some(2), "{rep}");
    let out = c.out().join("easy.mp4");
    assert_eq!(frames(&out), 384 - 96);
    // In step: paired one frame off either way, the frames match far worse.
    let kept = "between(n,48,167)+gte(n,216)";
    let (right, early, late) = (psnr(&out, "1", &src, kept), psnr(&out, "gte(n,1)", &src, kept), psnr(&out, "1", &src, "between(n,49,167)+gte(n,216)"));
    assert!(right > 28.0 && right > early + 3.0 && right > late + 3.0, "PSNR in step {right:.1}, one early {early:.1}, one late {late:.1}");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn tags_are_kept_dropped_set_and_filled_from_info_files() {
    let c = Case::new("meta");
    c.clip("plain.mp4", "320x180", 6);
    c.ffmpeg(&["-i", "plain.mp4", "-c", "copy", "-metadata", "title=Old Title", "-metadata", "artist=Someone", "-metadata", "comment=A note", "-metadata:s:a:0", "language=fre", "clip.mp4"]);
    let src = c.videos().join("clip.mp4");
    let then = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    std::fs::File::options().write(true).open(&src).unwrap().set_modified(then).unwrap();
    let format = |out: &Path| probe(out)["format"].clone();

    // By default the tags come along, and the date does not.
    c.encode(&[&src], &[]).ok();
    let f = format(&c.out().join("clip.mp4"));
    assert_eq!((tag(&f, "title"), tag(&f, "artist"), tag(&f, "comment")), (Some("Old Title"), Some("Someone"), Some("A note")));
    assert_ne!(mtime(&c.out().join("clip.mp4")), then);

    // Stripped: tags go, the track language stays, the date is the source's when asked.
    let bare = c.dir.join("out-bare");
    c.encode_into(&bare, &[&src], &["--strip-metadata", "--keep-dates"]).ok();
    let p = probe(&bare.join("clip.mp4"));
    assert_eq!((tag(&p["format"], "title"), tag(&p["format"], "artist"), tag(&p["format"], "comment")), (None, None, None));
    assert_eq!(tag(streams(&p, "audio")[0], "language"), Some("fre"));
    assert_eq!(mtime(&bare.join("clip.mp4")), then);

    // Set one by one: a template over the source's tags and the file name.
    let set = c.dir.join("out-set");
    c.encode_into(&set, &[&src], &["--meta", "title={title} ({file})", "--meta", "genre=Documentary", "--meta", "album={nothing|artist}"]).ok();
    let f = format(&set.join("clip.mp4"));
    assert_eq!((tag(&f, "title"), tag(&f, "genre"), tag(&f, "album"), tag(&f, "artist")), (Some("Old Title (clip)"), Some("Documentary"), Some("Someone"), Some("Someone")));

    // A yt-dlp info file next to the video fills the youtube preset.
    let info = r#"{"title": "From YouTube", "uploader": "A Channel", "upload_date": "20240131", "webpage_url": "https://example.com/watch?v=1", "description": "Two\nlines"}"#;
    std::fs::write(c.videos().join("plain.info.json"), info).unwrap();
    let yt = c.dir.join("out-yt");
    c.encode_into(&yt, &[&c.videos().join("plain.mp4")], &["--container", "mkv", "--meta-preset", "youtube"]).ok();
    let f = format(&yt.join("plain.mkv"));
    assert_eq!((tag(&f, "title"), tag(&f, "artist"), tag(&f, "date"), tag(&f, "purl")), (Some("From YouTube"), Some("A Channel"), Some("20240131"), Some("https://example.com/watch?v=1")));
    assert_eq!(tag(&f, "description"), Some("Two\nlines"));
    let r: Value = serde_json::from_slice(&std::fs::read(yt.join("plain.av1opt.json")).unwrap()).unwrap();
    assert_eq!(r["tags"]["title"], "From YouTube");
    // MP4 has no place for the URL tag: said in a note, the other tags are written.
    let yt4 = c.dir.join("out-yt4");
    c.encode_into(&yt4, &[&c.videos().join("plain.mp4")], &["--meta-preset", "youtube"]).ok();
    let f = format(&yt4.join("plain.mp4"));
    assert_eq!((tag(&f, "title"), tag(&f, "artist"), tag(&f, "purl")), (Some("From YouTube"), Some("A Channel"), None));
    let r: Value = serde_json::from_slice(&std::fs::read(yt4.join("plain.av1opt.json")).unwrap()).unwrap();
    assert!(r["notes"].to_string().contains("purl"), "{}", r["notes"]);
    // Without an info file, or told not to read it, the preset goes by the source's own tags.
    let own = c.dir.join("out-own");
    c.encode_into(&own, &[&src], &["--container", "mkv", "--meta-preset", "youtube"]).ok();
    assert_eq!((tag(&format(&own.join("clip.mkv")), "title"), tag(&format(&own.join("clip.mkv")), "artist")), (Some("Old Title"), Some("Someone")));
    let blind = c.dir.join("out-blind");
    c.encode_into(&blind, &[&c.videos().join("plain.mp4")], &["--container", "mkv", "--meta-preset", "youtube", "--no-info-json"]).ok();
    assert_eq!(tag(&format(&blind.join("plain.mkv")), "title"), None);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn odd_names_and_folders_are_handled() {
    let c = Case::new("names");
    let folder = c.videos().join("a 'quoted' folder: with, [brackets] & 100%");
    std::fs::create_dir_all(&folder).unwrap();
    let plain = c.clip("plain.mp4", "320x180", 4);
    let names = ["it's [one]: a, b; c.mp4", "-dash first %05d #.mp4", "ünï cödé 日本 \"q\".mp4", "two.dots.and spaces .mp4"];
    for n in names {
        std::fs::copy(&plain, folder.join(n)).unwrap();
    }
    std::fs::remove_file(&plain).unwrap();
    // The output folder is given relative to where av1opt runs, with a colon in it.
    let out = "o ut's [a]:b,c";
    let mut args: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), out.into()];
    args.extend(FAST.iter().map(Into::into));
    args.push(c.videos().into());
    c.av1opt(&args).ok().has("encoded 4, skipped 0, failed 0");
    let mirrored = c.dir.join(out).join("a 'quoted' folder: with, [brackets] & 100%");
    for n in names {
        assert_eq!(frames(&mirrored.join(n)), 96, "{n}");
        assert!(mirrored.join(n).with_extension("av1opt.json").exists(), "{n}");
    }
    // Scene mode builds more ffmpeg arguments out of the same names.
    let scenes = c.dir.join("out, scenes: 'x'");
    c.encode_into(&scenes, &[&folder.join(names[0]), &folder.join(names[1])], &["--scenes"]).ok().has("encoded 2, skipped 0, failed 0");
    assert_eq!(frames(&scenes.join(names[1])), 96);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn files_not_worth_it_are_skipped_once_and_bad_ones_fail_alone() {
    let c = Case::new("skips");
    let good = c.clip("good.mp4", "320x180", 4);
    // Already AV1.
    c.ffmpeg(&["-i", "good.mp4", "-c:v", "libsvtav1", "-preset", "12", "-crf", "40", "-c:a", "copy", "av1.mp4"]);
    // Already squeezed dry: nothing left to save at this quality.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=4", "-c:v", "libx264", "-preset", "veryslow", "-crf", "42", "-pix_fmt", "yuv420p", "lean.mp4"]);
    // Not a video at all, and a sound-only file.
    std::fs::write(c.videos().join("broken.mp4"), vec![7u8; 50_000]).unwrap();
    c.ffmpeg(&["-f", "lavfi", "-i", "sine=f=440:d=3", "-c:a", "aac", "sound.mp4"]);

    let r = c.encode(&[&c.videos()], &[]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("encoded 1, skipped 2, failed 2, already done 0");
    assert_eq!(c.outputs(), ["av1opt-log.tsv", "good.av1opt.json", "good.mp4"]);
    assert_eq!(frames(&good), frames(&c.out().join("good.mp4")));

    // Again: the skipped ones are not searched again, the failed ones are tried again.
    let r = c.encode(&[&c.videos()], &[]);
    r.has("encoded 0, skipped 2, failed 2, already done 1");
    assert_eq!(r.err.matches("skipped earlier").count(), 2, "{}", r.err);
    // Unless asked, or forced.
    let r = c.encode(&[&c.videos().join("lean.mp4"), &c.videos().join("av1.mp4")], &["--retry-skipped"]);
    assert_eq!(r.err.matches("skipped earlier").count(), 0, "{}", r.err);
    r.ok().has("encoded 0, skipped 2, failed 0");
    c.encode(&[&c.videos().join("av1.mp4")], &["--force"]).ok().has("encoded 1, skipped 0");
    assert_eq!(frames(&c.out().join("av1.mp4")), 96);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_never_lands_on_its_source_and_a_changed_source_is_noticed() {
    let c = Case::new("alias");
    let src = c.clip("film.mp4", "320x180", 4);
    let before = std::fs::read(&src).unwrap();
    // The source under the name the output would get: a second name for the same file.
    std::fs::hard_link(&src, c.out().join("film.mp4")).unwrap();
    let r = c.encode(&[&src], &["--overwrite"]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("the output would be written over this same video");
    assert_eq!(std::fs::read(&src).unwrap(), before);
    // An output folder that is the folder of the videos by another way.
    let link = c.dir.join("same");
    std::os::unix::fs::symlink(c.videos(), &link).unwrap();
    for out in [link.clone(), c.videos().join("../videos")] {
        let r = c.encode_into(&out, &[&src], &["--overwrite"]);
        assert_eq!(r.code, Some(3), "{}", r.err);
        r.has("the output would be written over this same video");
        assert_eq!(std::fs::read(&src).unwrap(), before);
    }

    // Encoded for real; then the same name holds another video.
    std::fs::remove_file(c.out().join("film.mp4")).unwrap();
    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0");
    let made = std::fs::read(c.out().join("film.mp4")).unwrap();
    c.encode(&[&src], &[]).ok().has("already done 1");
    c.clip("film.mp4", "320x180", 6);
    let r = c.encode(&[&src], &[]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("was made from this file when it was another size");
    assert_eq!(std::fs::read(c.out().join("film.mp4")).unwrap(), made);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn folders_are_mirrored_and_same_names_do_not_collide_silently() {
    let c = Case::new("layout");
    // Each a different length, so an output made from the wrong one shows.
    let (s1, s2, other) = (c.videos().join("show/season 1/e1.mp4"), c.videos().join("show/season 2/e1.mp4"), c.videos().join("other/e1.mp4"));
    for (secs, to) in [(2, &s1), (3, &s2), (4, &other)] {
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(c.clip("clip.mp4", "320x180", secs), to).unwrap();
    }
    std::fs::write(c.videos().join("show/notes.txt"), "not a video").unwrap();
    let made_from = |out: &Path, src: &Path| {
        let report: Value = serde_json::from_slice(&std::fs::read(out.with_extension("av1opt.json")).unwrap()).unwrap();
        assert_eq!(report["input"].as_str().map(Path::new), Some(std::fs::canonicalize(src).unwrap().as_path()), "{}", out.display());
        assert_eq!(frames(out), frames(src), "{}", out.display());
    };

    c.encode(&[&c.videos().join("show")], &[]).ok().has("encoded 2, skipped 0, failed 0");
    made_from(&c.out().join("season 1/e1.mp4"), &s1);
    made_from(&c.out().join("season 2/e1.mp4"), &s2);
    assert!(!c.out().join("notes.txt").exists());

    // Two files named alike, given one by one, would land on one output: the second says so,
    // and the first one's output is left as it was.
    let flat = c.dir.join("out-flat");
    let r = c.encode_into(&flat, &[&s1, &other], &[]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("encoded 1, skipped 0, failed 1").has("output name collision");
    made_from(&flat.join("e1.mp4"), &s1);

    // The folders they sit in, given together, each keep their name: nothing collides.
    let apart = c.dir.join("out-apart");
    let r = c.encode_into(&apart, &[&c.videos().join("show/season 1"), &c.videos().join("other")], &[]);
    r.ok().has("encoded 2, skipped 0, failed 0");
    made_from(&apart.join("season 1/e1.mp4"), &s1);
    made_from(&apart.join("other/e1.mp4"), &other);
}

/// The first video stream as ffprobe sees it (covers left out).
fn video(path: &Path) -> Value {
    streams(&probe(path), "video")[0].clone()
}

/// Start of the first sound track minus start of the video, in seconds.
fn sound_lead(path: &Path) -> f64 {
    let p = probe(path);
    let start = |s: &Value| s["start_time"].as_str().and_then(|t| t.parse::<f64>().ok()).unwrap_or_else(|| panic!("no start time: {s}"));
    start(streams(&p, "audio")[0]) - start(streams(&p, "video")[0])
}

/// When each frame of the first video stream is shown, from the first one, in seconds.
fn frame_times(path: &Path) -> Vec<f64> {
    let out = ffprobe(&["-select_streams", "v:0", "-show_entries", "frame=best_effort_timestamp_time", "-of", "csv=p=0"], path);
    let mut t: Vec<f64> = out.lines().filter_map(|l| l.trim().trim_end_matches(',').parse().ok()).collect();
    t.sort_by(f64::total_cmp);
    let first = t.first().copied().unwrap_or(0.0);
    t.iter().map(|x| x - first).collect()
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn interlaced_video_comes_out_progressive() {
    let c = Case::new("interlaced");
    // 50 fields a second, top field first, as a DVD or a TV recording has them.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=352x288:r=50:d=6", "-f", "lavfi", "-i", "sine=f=440:d=6", "-vf", "tinterlace=interleave_top,fieldorder=tff",
        "-c:v", "mpeg2video", "-flags", "+ilme+ildct", "-q:v", "3", "-c:a", "mp2", "-b:a", "128k", "tv.ts",
    ]);
    let src = c.videos().join("tv.ts");
    assert_eq!(video(&src)["field_order"], "tt");
    c.encode(&[&src], &[]).ok().has("encoded 1,");
    let out = c.out().join("tv.mp4");
    let v = video(&out);
    assert_eq!(v["field_order"], "progressive", "{v}");
    assert_eq!(v["r_frame_rate"], "25/1");
    assert_eq!(frames(&out), frames(&src));
    assert_eq!(streams(&probe(&out), "audio")[0]["codec_name"], "opus");
    assert!((sound_lead(&out) - sound_lead(&src)).abs() < 0.03, "{} against {}", sound_lead(&out), sound_lead(&src));
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn variable_frame_rate_keeps_every_frame_at_its_time() {
    let c = Case::new("vfr");
    // The first two seconds have all 24 frames, the rest every third: a screen recording.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=8", "-f", "lavfi", "-i", "sine=f=440:d=8", "-vf", "select='lt(n,48)+not(mod(n,3))'", "-fps_mode", "vfr",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "screen.mkv",
    ]);
    let src = c.videos().join("screen.mkv");
    let want = frame_times(&src);
    assert_eq!(want.len(), 96);
    for (extra, dir) in [(&[][..], "out"), (&["--scenes"][..], "out-scenes"), (&["--container", "mkv"][..], "out-mkv")] {
        let out_dir = c.dir.join(dir);
        c.encode_into(&out_dir, &[&src], extra).ok().has("encoded 1,");
        let out = out_dir.join(if dir == "out-mkv" { "screen.mkv" } else { "screen.mp4" });
        let got = frame_times(&out);
        assert_eq!(got.len(), want.len(), "{dir}");
        let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(worst < 0.012, "{dir}: a frame is {worst:.3} s from its place");
        assert_in_step(&out, &src, "1");
        assert!((sound_lead(&out) - sound_lead(&src)).abs() < 0.03, "{dir}");
    }
    // Left to choose its own clips, the search would aim below the target and count on the
    // whole video being scored and repaired after; these frames can't be set against the
    // source's one for one, so it aims at the target itself.
    let args: Vec<std::ffi::OsString> = ["encode", "-o"].iter().map(Into::into).chain([c.dir.join("out-own").into(), "--preset".into(), "10".into(), src.clone().into()]).collect();
    c.av1opt(&args).ok().has("the source's frames are shown for unequal times").has("searching CRF for VMAF >= 93 (").has("encoded 1,");

    // Matroska's header names 24 fps here whatever the frames do. Scene mode cuts chunks at
    // a constant rate, which would show 94 frames twice: it notices and encodes in one pass.
    let r: Value = serde_json::from_slice(&std::fs::read(c.dir.join("out-scenes/screen.av1opt.json")).unwrap()).unwrap();
    assert_eq!(r["mode"], "whole");
    assert!(r["notes"].to_string().contains("uneven times (96 frames; at a constant 24 fps 0 would be dropped and 94 shown twice)"), "{}", r["notes"]);
    assert!(std::fs::read_dir(c.dir.join("out-scenes")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with(".av1opt-")));

    // A camera whose clock drifts: every 25th frame stays a quarter longer, on a 90 kHz
    // clock, under a header that names a rate. Counted in frames of that rate, each frame
    // was moved to the nearest whole one (up to half a frame off, and a spot check then
    // compared frames with their neighbours). In one pass too, every frame keeps its tick.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=8", "-f", "lavfi", "-i", "sine=f=440:d=8", "-vf", "settb=1/90000,setpts='N*3750+floor(N/25)*900'",
        "-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-video_track_timescale", "90000",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "drift.mp4",
    ]);
    let src = c.videos().join("drift.mp4");
    let out_dir = c.dir.join("out-drift");
    c.encode_into(&out_dir, &[&src], &[]).ok().has("encoded 1,");
    let (got, want) = (frame_times(&out_dir.join("drift.mp4")), frame_times(&src));
    assert_eq!((got.len(), want.len()), (192, 192));
    assert!(want.windows(2).any(|w| w[1] - w[0] > 0.05), "the source's frames should come unevenly");
    let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(worst < 0.00002, "a frame is {worst:.6} s from its place");
    assert_in_step(&out_dir.join("drift.mp4"), &src, "1");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_phone_video_stays_the_way_up_it_plays() {
    let c = Case::new("rotated");
    c.clip("flat.mp4", "320x180", 4);
    c.ffmpeg(&["-display_rotation", "90", "-i", "flat.mp4", "-c", "copy", "phone.mp4"]);
    let src = c.videos().join("phone.mp4");
    c.encode(&[&src], &[]).ok().has("encoded 1,");
    let out = c.out().join("phone.mp4");
    // Played, both are 180 wide and 320 high, and show the same picture (ffmpeg turns frames
    // by the rotation it finds, so the comparison is of what a player shows).
    let shown = |p: &Path| -> (u64, u64) {
        let v = video(p);
        let turned = v["side_data_list"].as_array().and_then(|l| l.iter().find_map(|d| d["rotation"].as_f64())).is_some_and(|r| (r.abs() - 90.0).abs() < 1.0 || (r.abs() - 270.0).abs() < 1.0);
        let (w, h) = (v["width"].as_u64().unwrap(), v["height"].as_u64().unwrap());
        if turned { (h, w) } else { (w, h) }
    };
    assert_eq!(shown(&src), (180, 320));
    assert_eq!(shown(&out), (180, 320));
    assert_eq!(frames(&out), 96);
    assert_in_step(&out, &src, "1");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn cover_art_is_kept_and_never_taken_for_the_video() {
    let c = Case::new("covers");
    c.clip("plain.mp4", "320x180", 4);
    c.ffmpeg(&["-f", "lavfi", "-i", "color=c=red:s=64x64", "-frames:v", "1", "cover.jpg"]);
    // The cover after the video, the cover before it, and as a Matroska attachment.
    c.ffmpeg(&["-i", "plain.mp4", "-i", "cover.jpg", "-map", "0", "-map", "1", "-c", "copy", "-disposition:v:1", "attached_pic", "after.mp4"]);
    c.ffmpeg(&["-i", "plain.mp4", "-i", "cover.jpg", "-map", "1", "-map", "0", "-c", "copy", "-disposition:v:0", "attached_pic", "before.mp4"]);
    c.ffmpeg(&["-i", "plain.mp4", "-attach", "cover.jpg", "-metadata:s:t", "mimetype=image/jpeg", "-metadata:s:t", "filename=folder.jpg", "-c", "copy", "attached.mkv"]);
    std::fs::remove_file(c.videos().join("plain.mp4")).unwrap();
    std::fs::remove_file(c.videos().join("cover.jpg")).unwrap();

    let covers = |p: &Path| -> Vec<Value> {
        probe(p)["streams"].as_array().unwrap().iter().filter(|s| s["disposition"]["attached_pic"] == 1 || s["codec_type"] == "attachment").cloned().collect()
    };
    c.encode(&[&c.videos()], &[]).ok().has("encoded 3, skipped 0, failed 0");
    for name in ["after.mp4", "before.mp4", "attached.mp4"] {
        let out = c.out().join(name);
        let v = video(&out);
        assert_eq!((v["codec_name"].as_str(), v["width"].as_u64()), (Some("av1"), Some(320)), "{name}");
        assert_eq!(frames_of(&out, &v), 96, "{name}");
        let cv = covers(&out);
        assert_eq!(cv.len(), 1, "{name}");
        assert_eq!((cv[0]["codec_name"].as_str(), cv[0]["width"].as_u64()), (Some("mjpeg"), Some(64)), "{name}");
    }
    // In Matroska a cover is an attachment with a file name (ffprobe shows a picture
    // attachment as a cover stream carrying that name), the one it had if it had one.
    let mkv = c.dir.join("out-mkv");
    c.encode_into(&mkv, &[&c.videos()], &["--container", "mkv"]).ok().has("encoded 3, skipped 0, failed 0");
    for name in ["after.mkv", "before.mkv", "attached.mkv"] {
        let cv = covers(&mkv.join(name));
        assert_eq!(cv.len(), 1, "{name}");
        assert_eq!((cv[0]["codec_name"].as_str(), tag(&cv[0], "mimetype")), (Some("mjpeg"), Some("image/jpeg")), "{name}: {}", cv[0]);
        assert!(tag(&cv[0], "filename").is_some_and(|f| f.ends_with(".jpg")), "{name}: {}", cv[0]);
        assert_eq!(frames_of(&mkv.join(name), &video(&mkv.join(name))), 96, "{name}");
    }
    assert_eq!(tag(&covers(&mkv.join("attached.mkv"))[0], "filename"), Some("folder.jpg"));
}

/// Frames of one given video stream, counted by decoding.
fn frames_of(path: &Path, stream: &Value) -> u64 {
    let spec = stream["index"].as_u64().unwrap().to_string();
    let out = ffprobe(&["-select_streams", &spec, "-count_frames", "-show_entries", "stream=nb_read_frames", "-of", "csv=p=0"], path);
    out.trim().trim_end_matches(',').parse().unwrap_or_else(|_| panic!("frame count of {}: {out:?}", path.display()))
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn odd_sizes_full_chroma_and_wide_pixels() {
    let c = Case::new("shapes");
    // Odd width and height, 4:4:4.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=321x181:r=24:d=4", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv444p", "odd.mkv"]);
    // 4:2:2, 10 bits.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=4", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv422p10le", "p422.mkv"]);
    // A DVD's pixels: 352x288 shown 16:9.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=352x288:r=25:d=4", "-vf", "setsar=16/11", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "wide.mp4"]);
    // Full-range colour, as phones and screen recorders write.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=4", "-vf", "scale=out_range=full,setparams=range=full", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuvj420p", "full.mp4"]);
    c.encode(&[&c.videos()], &[]).ok().has("encoded 4, skipped 0, failed 0");

    let v = video(&c.out().join("odd.mp4"));
    assert_eq!((v["width"].as_u64(), v["height"].as_u64(), v["pix_fmt"].as_str()), (Some(320), Some(180), Some("yuv420p10le")));
    assert_eq!(frames(&c.out().join("odd.mp4")), 96);
    let v = video(&c.out().join("p422.mp4"));
    assert_eq!(v["pix_fmt"], "yuv420p10le");
    assert_in_step(&c.out().join("p422.mp4"), &c.videos().join("p422.mkv"), "1");
    let (src, out) = (video(&c.videos().join("wide.mp4")), video(&c.out().join("wide.mp4")));
    assert_eq!(src["sample_aspect_ratio"], "16:11");
    assert_eq!((out["sample_aspect_ratio"].as_str(), out["display_aspect_ratio"].as_str()), (Some("16:11"), src["display_aspect_ratio"].as_str()));
    let (src, out) = (video(&c.videos().join("full.mp4")), video(&c.out().join("full.mp4")));
    assert_eq!(src["color_range"], "pc");
    assert_eq!(out["color_range"], "pc", "{out}");
    assert_in_step(&c.out().join("full.mp4"), &c.videos().join("full.mp4"), "1");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sound_and_picture_start_as_far_apart_as_before() {
    let c = Case::new("sync");
    c.clip("plain.mp4", "320x180", 6);
    // A transport stream starts well after zero; a delayed sound track; a late video.
    c.ffmpeg(&["-i", "plain.mp4", "-c", "copy", "-muxdelay", "1.4", "stream.ts"]);
    c.ffmpeg(&["-i", "plain.mp4", "-itsoffset", "0.5", "-i", "plain.mp4", "-map", "0:v", "-map", "1:a", "-c", "copy", "late-sound.mkv"]);
    c.ffmpeg(&["-itsoffset", "0.5", "-i", "plain.mp4", "-i", "plain.mp4", "-map", "0:v", "-map", "1:a", "-c", "copy", "late-picture.mkv"]);
    std::fs::remove_file(c.videos().join("plain.mp4")).unwrap();
    for container in ["mp4", "mkv"] {
        let out_dir = c.dir.join(format!("out-{container}"));
        c.encode_into(&out_dir, &[&c.videos()], &["--container", container]).ok().has("encoded 3, skipped 0, failed 0");
        for name in ["stream.ts", "late-sound.mkv", "late-picture.mkv"] {
            let (src, out) = (c.videos().join(name), out_dir.join(name).with_extension(container));
            let (before, after) = (sound_lead(&src), sound_lead(&out));
            assert!((before - after).abs() < 0.03, "{name} to {container}: sound led by {before:.3} s, now {after:.3} s");
            assert_eq!(frames(&out), 144, "{name} to {container}");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn other_containers_codecs_and_frame_rates_go_in() {
    let c = Case::new("formats");
    let make = |name: &str, rate: &str, codec: &[&str]| {
        let v = format!("testsrc2=s=320x180:r={rate}:d=4");
        let mut args = vec!["-f", "lavfi", "-i", &v, "-f", "lavfi", "-i", "sine=f=440:d=4"];
        args.extend(codec);
        args.push(name);
        c.ffmpeg(&args);
    };
    make("old.avi", "25", &["-c:v", "mpeg4", "-q:v", "3", "-c:a", "libmp3lame", "-b:a", "128k"]);
    make("web.webm", "30", &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-crf", "20", "-b:v", "0", "-c:a", "libopus", "-b:a", "64k"]);
    make("film.mkv", "24000/1001", &["-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-bf", "3", "-c:a", "ac3", "-b:a", "192k"]);
    make("ntsc.mov", "30000/1001", &["-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le"]);
    make("game.mp4", "60", &["-c:v", "libx265", "-preset", "ultrafast", "-crf", "16", "-x265-params", "log-level=error", "-tag:v", "hvc1", "-c:a", "aac"]);
    make("disc.mpg", "25", &["-c:v", "mpeg2video", "-q:v", "3", "-c:a", "mp2", "-b:a", "128k"]);
    c.encode(&[&c.videos()], &[]).ok().has("encoded 6, skipped 0, failed 0");
    for (name, rate, sound) in [("old.avi", "25/1", "mp3"), ("web.webm", "30/1", "opus"), ("film.mkv", "24000/1001", "opus"), ("ntsc.mov", "30000/1001", "opus"), ("game.mp4", "60/1", "aac"), ("disc.mpg", "25/1", "opus")] {
        let (src, out) = (c.videos().join(name), c.out().join(name).with_extension("mp4"));
        let p = probe(&out);
        assert_eq!(streams(&p, "video")[0]["r_frame_rate"], rate, "{name}");
        assert_eq!(streams(&p, "audio")[0]["codec_name"], sound, "{name}");
        assert_eq!(frames(&out), frames(&src), "{name}");
        assert_in_step(&out, &src, "1");
        assert!((duration(&out) - duration(&src)).abs() < 0.1, "{name}: {} against {}", duration(&out), duration(&src));
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn raw_dv_is_encoded_at_its_own_frame_rate() {
    let c = Case::new("dv");
    // ffprobe reads its average rate as 60000 a second, from the demuxer's clock.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=720x576:r=25:d=4", "-f", "lavfi", "-i", "sine=f=440:d=4:r=48000",
        "-c:v", "dvvideo", "-pix_fmt", "yuv420p", "-c:a", "pcm_s16le", "-ac", "2", "-f", "dv", "tape.dv",
    ]);
    let src = c.videos().join("tape.dv");
    assert_eq!(video(&src)["avg_frame_rate"], "60000/1", "the case this is about");
    c.encode(&[&src], &[]).ok().has("720x576 25.00 fps").has("encoded 1, skipped 0, failed 0");
    let out = c.out().join("tape.mp4");
    assert_eq!(video(&out)["r_frame_rate"], "25/1");
    assert_eq!(frames(&out), frames(&src));
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn very_short_videos_are_encoded_or_refused_cleanly() {
    let c = Case::new("short");
    for (name, n) in [("one-second.mp4", "24"), ("half.mp4", "12"), ("three-frames.mp4", "3"), ("one-frame.mp4", "1")] {
        c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=4", "-frames:v", n, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", name]);
    }
    let r = c.encode(&[&c.videos()], &["--force"]);
    assert!(!r.err.contains("panicked"), "{}", r.err);
    // Whatever was written is whole; whatever was not left nothing behind.
    for (name, n) in [("one-second.mp4", 24), ("half.mp4", 12), ("three-frames.mp4", 3), ("one-frame.mp4", 1)] {
        let out = c.out().join(name);
        if out.exists() {
            assert_eq!(frames(&out), n, "{name}");
            assert!(out.with_extension("av1opt.json").exists(), "{name}");
        } else {
            assert!(!out.with_extension("av1opt.json").exists(), "{name}");
        }
    }
    assert!(c.outputs().iter().all(|n| !n.starts_with(".av1opt-")), "{:?}", c.outputs());
    // As it stands: a second is enough, less is skipped with the reason.
    r.ok().has("encoded 1, skipped 3, failed 0");
    assert_eq!(r.err.matches("skipped: no usable duration").count(), 3, "{}", r.err);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_video_that_starts_late_is_measured_and_cut_from_where_it_starts() {
    // Matroska states when such a file ends, not how long it is, and an MPEG-TS seek lands
    // past the place it was sent to and gives no frames, without an error.
    let c = Case::new("late");
    let base = c.clip("base.mkv", "320x180", 4);
    for (name, format) in [("late-mkv.mkv", "matroska"), ("late-ts.ts", "mpegts")] {
        c.ffmpeg(&["-i", "base.mkv", "-c", "copy", "-output_ts_offset", "5", "-f", format, name]);
    }
    let want = frames(&base);
    std::fs::remove_file(&base).unwrap();
    c.encode(&[&c.videos()], &[]).ok().has("encoded 2, skipped 0, failed 0");
    for stem in ["late-mkv", "late-ts"] {
        let out = c.out().join(format!("{stem}.mp4"));
        assert_eq!(frames(&out), want, "{stem}");
        assert!((duration(&out) - 4.0).abs() < 0.2, "{stem}: {}", duration(&out));
        // Read as 9 s long, its samples and checks would lie past the end of the picture.
        let checks = verify_scores(&c.report(stem));
        assert!(checks.iter().all(|v| *v > 80.0), "{stem}: {checks:?}");
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_stream_whose_seeks_land_late_is_cut_at_the_frames_asked_for() {
    // Key frames eight seconds apart in a file with no index: a seek lands on the next one, past
    // the sample, the spot check or the scene it was sent for. Cut from there, the checks compared
    // other frames than the encode's, and scenes came out short.
    let c = Case::new("late-seek");
    c.scenes_clip("scenes.mp4");
    c.ffmpeg(&[
        "-i", "scenes.mp4", "-map", "0:v", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p",
        "-g", "192", "-keyint_min", "192", "-sc_threshold", "0", "-f", "mpegts", "gop.ts",
    ]);
    std::fs::remove_file(c.videos().join("scenes.mp4")).unwrap();
    let src = c.videos().join("gop.ts");
    c.encode(&[&src], &["--scenes=always"]).ok().has("encoded 1, skipped 0, failed 0");
    let report = c.report("gop");
    assert!(report["chunks"].as_array().unwrap().len() > 1, "{report}");
    let checks = verify_scores(&report);
    assert!(checks.iter().all(|v| *v > 80.0), "{checks:?}");
    assert_eq!(frames(&c.out().join("gop.mp4")), 576);
}

/// Start of the first packet of a stream, in the file's timestamps.
fn first_packet(path: &Path, stream: &str) -> f64 {
    let out = ffprobe(&["-select_streams", stream, "-read_intervals", "%+#32", "-show_entries", "packet=pts_time", "-of", "csv=p=0"], path);
    out.lines().filter_map(|l| l.trim().trim_end_matches(',').parse::<f64>().ok()).fold(f64::INFINITY, f64::min)
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_picture_inside_longer_sound_keeps_its_place_in_every_container() {
    // Sound from 3 s to 15 s, the picture from 5 s to 13 s: Matroska states where the picture
    // ends and MP4 how long it is, and the check of the length has to see past that.
    let c = Case::new("picture-inside");
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=8", "-f", "lavfi", "-i", "sine=f=440:d=12", "-map", "0", "-map", "1",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "base.mkv",
    ]);
    for name in ["inside.mkv", "inside.mp4"] {
        c.ffmpeg(&["-itsoffset", "5", "-i", "base.mkv", "-itsoffset", "3", "-i", "base.mkv", "-map", "0:v", "-map", "1:a", "-c", "copy", name]);
    }
    std::fs::remove_file(c.videos().join("base.mkv")).unwrap();
    for name in ["inside.mkv", "inside.mp4"] {
        for container in ["mp4", "mkv"] {
            let out_dir = c.dir.join(format!("out-{name}-{container}"));
            let src = c.videos().join(name);
            c.encode_into(&out_dir, &[&src], &["--container", container]).ok().has("encoded 1, skipped 0, failed 0");
            let out = out_dir.join("inside").with_extension(container);
            assert_eq!(frames(&out), 192, "{name} to {container}");
            let lead = |p: &Path| first_packet(p, "v:0") - first_packet(p, "a:0");
            assert!((lead(&out) - lead(&src)).abs() < 0.03, "{name} to {container}: the sound led by {:.3} s, now by {:.3} s", lead(&src), lead(&out));
            assert!(verify_scores(&c.report_in(&out_dir, "inside")).iter().all(|v| *v > 80.0), "{name} to {container}");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_video_whose_picture_changes_size_on_the_way_is_refused_with_the_sizes() {
    let c = Case::new("sizes");
    // Two recordings joined without encoding them, as a recorder of a live stream leaves them
    // when the stream changes quality: the file says 320x180, and its second half is 480x270.
    for (name, size) in [("a.ts", "320x180"), ("b.ts", "480x270")] {
        c.ffmpeg(&["-f", "lavfi", "-i", &format!("testsrc2=s={size}:r=24:d=6"), "-f", "lavfi", "-i", "sine=f=440:d=6", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-g", "24", "-pix_fmt", "yuv420p", "-c:a", "aac", "-f", "mpegts", name]);
    }
    std::fs::write(c.videos().join("list.txt"), "file a.ts\nfile b.ts\n").unwrap();
    c.ffmpeg(&["-f", "concat", "-i", "list.txt", "-c", "copy", "-f", "mpegts", "live.ts"]);
    for part in ["a.ts", "b.ts", "list.txt"] {
        std::fs::remove_file(c.videos().join(part)).unwrap();
    }
    let live = c.videos().join("live.ts");
    let r = c.encode(&[&live], &[]);
    r.has("failed 1").has("the picture changes size during the video (320x180, then 480x270)").has("no output was written");
    assert!(!c.out().join("live.mp4").exists() && !c.out().join("live.av1opt.json").exists());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_file_cut_off_is_refused_with_the_reason_and_leaves_nothing() {
    let c = Case::new("cutoff");
    // Far before its stated end: the samples have no frames to come from.
    let long = c.clip("long.mkv", "320x180", 60);
    let bytes = std::fs::read(&long).unwrap();
    std::fs::write(&long, &bytes[..bytes.len() / 10]).unwrap();
    c.encode(&[&long], &[]).has("failed 1").has("no picture at").has("ends earlier than it says");
    // Near it: the samples are fine, and the encode comes out too short.
    let short = c.clip("short.mkv", "320x180", 4);
    let bytes = std::fs::read(&short).unwrap();
    std::fs::write(&short, &bytes[..bytes.len() * 6 / 10]).unwrap();
    c.encode(&[&short], &[]).has("failed 1").has("the source may be cut off or damaged");
    assert_eq!(c.outputs(), ["av1opt-log.tsv"]);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_name_with_no_room_for_its_report_is_refused_before_the_work() {
    let c = Case::new("longname");
    let clip = c.clip("clip.mkv", "320x180", 2);
    // As long as a name can be here and still leave room for `.av1opt.json`, then one byte
    // more. (How long that is depends on the filesystem.)
    let takes = |n: &usize| std::fs::write(c.out().join("n".repeat(*n)), b"").is_ok() && std::fs::remove_file(c.out().join("n".repeat(*n))).is_ok();
    let longest = (1..=255).rev().find(takes).unwrap();
    let stem = longest - ".av1opt.json".len();
    let (fits, over) = (c.videos().join(format!("{}.mkv", "f".repeat(stem))), c.videos().join(format!("{}.mkv", "o".repeat(stem + 1))));
    std::fs::copy(&clip, &fits).unwrap();
    std::fs::rename(&clip, &over).unwrap();
    let r = c.encode(&[&over], &[]);
    r.has("failed 1").has("the file name is too long");
    assert!(!r.err.contains("sample 1/"), "{}", r.err);
    assert_eq!(c.outputs(), ["av1opt-log.tsv"]);
    c.encode(&[&fits], &[]).ok().has("encoded 1,");
    assert_eq!(c.outputs().len(), 3, "{:?}", c.outputs());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_name_that_is_not_text_is_refused_and_no_other_file_is_taken_for_it() {
    use std::os::unix::ffi::OsStrExt;
    let c = Case::new("nottext");
    // What the name turns into when it is made text: another video, there to be opened.
    let other = c.clip("w\u{fffd}.mkv", "320x180", 2);
    let odd = c.videos().join(std::ffi::OsStr::from_bytes(b"w\xff.mkv"));
    std::fs::copy(&other, &odd).unwrap();
    c.encode(&[&odd], &[]).has("failed 1").has("not valid UTF-8");
    assert_eq!(c.outputs(), ["av1opt-log.tsv"]);
    // A scan of the folder goes through and lists both.
    let r = c.av1opt(&[std::ffi::OsStr::new("scan"), c.videos().as_os_str()]);
    r.ok().has("found 2 video files");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_file_that_leads_to_other_videos_is_not_encoded_even_when_forced() {
    let c = Case::new("not-a-video");
    let elsewhere = c.dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(c.clip("secret.mp4", "320x180", 4), elsewhere.join("secret.mp4")).unwrap();
    let secret = elsewhere.join("secret.mp4");
    let manifest = format!(
        "<?xml version=\"1.0\"?><MPD xmlns=\"urn:mpeg:dash:schema:mpd:2011\" type=\"static\" mediaPresentationDuration=\"PT3S\" minBufferTime=\"PT1S\" profiles=\"urn:mpeg:dash:profile:isoff-on-demand:2011\"><Period><AdaptationSet mimeType=\"video/mp4\"><Representation id=\"1\" bandwidth=\"1000\" width=\"320\" height=\"180\"><BaseURL>{}</BaseURL></Representation></AdaptationSet></Period></MPD>",
        secret.display()
    );
    std::fs::write(c.videos().join("dash.mkv"), manifest).unwrap();
    std::fs::write(c.videos().join("list.mkv"), format!("ffconcat version 1.0\nfile {}\nduration 4\n", secret.display())).unwrap();
    for name in ["dash.mkv", "list.mkv"] {
        c.encode(&[&c.videos().join(name)], &["--force"]).has("failed 1").has("not a video file in a format av1opt reads");
    }
    let made: Vec<String> = c.outputs().into_iter().filter(|n| n != "av1opt-log.tsv").collect();
    assert!(made.is_empty(), "{made:?}");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_temp_folder_laid_out_ahead_of_the_run_is_not_used() {
    // What someone who can write to the output folder could do: the old folder name was the
    // process number, known here because the shell becomes av1opt under its own number.
    let c = Case::new("planted-temp");
    let src = c.clip("clip.mp4", "320x180", 4);
    let (report, video) = (c.dir.join("victim-report"), c.dir.join("victim-video"));
    std::fs::write(&report, b"precious report").unwrap();
    std::fs::write(&video, b"precious video").unwrap();
    let script = "t=\"$1/.av1opt-tmp-$$\"; mkdir \"$t\"; ln -s \"$2\" \"$t/clip.av1opt.json\"; ln -s \"$3\" \"$t/partial.mp4\"; shift 3; exec \"$@\"";
    let template = c.command();
    let mut sh = Command::new("sh");
    sh.current_dir(&c.dir).stdin(Stdio::null()).envs(template.get_envs().filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned()))));
    let o = sh
        .args(["-c", script, "sh"])
        .args([c.out().as_os_str(), report.as_os_str(), video.as_os_str()])
        .arg(env!("CARGO_BIN_EXE_av1opt"))
        .arg("encode").arg("-o").arg(c.out()).args(FAST).arg("--force").arg(&src)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(std::fs::read(&report).unwrap(), b"precious report");
    assert_eq!(std::fs::read(&video).unwrap(), b"precious video");
    let out = c.out().join("clip.mp4");
    assert!(std::fs::symlink_metadata(&out).unwrap().file_type().is_file(), "the output is a file of its own");
    assert_eq!(frames(&out), 96);
    // The run's own folder is gone, and the one laid out is still as it was left.
    let left: Vec<PathBuf> = entries(&c.out(), ".av1opt-tmp-");
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].join("partial.mp4").is_symlink());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sound_that_runs_on_after_the_picture_is_kept_whole() {
    // A recording left running: 12 s of picture under 30 s of sound. The container says 30 s,
    // so samples and spot checks used to be asked of seconds that have no frames.
    let c = Case::new("tail");
    // MP4 states a stream's length in the stream, Matroska in a tag.
    for name in ["tail.mp4", "tagged.mkv"] {
        c.ffmpeg(&[
            "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=12", "-f", "lavfi", "-i", "sine=f=440:d=30", "-c:v", "libx264", "-preset", "ultrafast",
            "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", name,
        ]);
    }
    let r = c.encode(&[&c.videos()], &[]);
    r.ok().has("encoded 2, skipped 0, failed 0");
    for (name, stem) in [("tail.mp4", "tail"), ("tagged.mkv", "tagged")] {
        let out = c.out().join(format!("{stem}.mp4"));
        assert_eq!(frames(&out), 288, "{name}");
        assert!((duration(&out) - 30.0).abs() < 0.2, "{name}: {}", duration(&out));
        assert_eq!(packets_md5(&out, "a:0"), packets_md5(&c.videos().join(name), "a:0"), "{name}");
        let report = c.report(stem);
        let notes = report["notes"].to_string();
        assert!(notes.contains("the picture stops at 0:00:12, sound or subtitles run on to 0:00:30"), "{name}: {notes}");
        assert!(report["verify_vmaf"].as_array().is_some_and(|v| v.len() == 2), "{name}: {report}");
    }
}

/// Settings slow enough to catch an encode in the middle.
const SLOW: [&str; 6] = ["--preset", "6", "--samples", "2", "--sample-secs", "2"];

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_finished_chunk_swapped_for_another_stream_is_encoded_again_on_resuming() {
    let c = Case::new("swapped-chunk");
    let src = c.scenes_clip("s.mp4");
    let args = || {
        let mut a: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into(), "--scenes".into()];
        a.extend(SLOW.iter().map(Into::into));
        a.push(src.clone().into());
        a
    };
    let mut child = c.command().args(args()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(Running).unwrap();
    wait_until("the first finished chunk", 180, || entries(&c.out(), ".av1opt-work-").iter().any(|w| w.join("chunk00000.obu").exists()));
    child.kill().unwrap();
    child.wait().unwrap();
    wait_until("ffmpeg to end with av1opt", 5, || ffmpegs_under(&c.dir).is_empty());
    // A valid AV1 stream of as many frames, all red, where the first chunk's encode was: what
    // anybody who could write into the work folder could leave there.
    let work = entries(&c.out(), ".av1opt-work-").remove(0);
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(work.join("chunk00000.json")).unwrap()).unwrap();
    let count = record["frames"].as_u64().unwrap().to_string();
    let swapped = work.join("chunk00000.obu");
    c.ffmpeg(&["-f", "lavfi", "-i", "color=c=red:s=640x360:r=24", "-frames:v", &count, "-pix_fmt", "yuv420p10le", "-c:v", "libsvtav1", "-preset", "12", "-crf", "50", "-f", "obu", swapped.to_str().unwrap()]);

    let r = c.av1opt(&args());
    r.ok().has("note: chunk 1 is encoded again: its encode").has("encoded 1, skipped 0, failed 0");
    let out = c.out().join("s.mp4");
    assert_eq!(frames(&out), 576);
    // Had the red chunk been taken over, the first scene would be red and out of step.
    assert_in_step(&out, &src, "1");
}

/// Names and contents of everything under `dir`, with each one's date, to show it was left as
/// it was.
fn everything_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = std::fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            found.push((path.clone(), Vec::new(), meta.modified().unwrap()));
            found.extend(everything_under(&path));
        } else {
            found.push((path.clone(), std::fs::read(&path).unwrap(), meta.modified().unwrap()));
        }
    }
    found.sort();
    found
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_temporary_folder_renamed_and_replaced_by_a_link_in_a_shared_output_folder_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    let c = Case::new("shared-output");
    let src = c.clip("a.mp4", "640x360", 6);
    // An output folder anyone can write to, without the sticky bit: anyone may rename what is
    // in it. Somebody else's folder, with a file at the name av1opt's encode has.
    std::fs::set_permissions(c.out(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let theirs = c.dir.join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    std::fs::write(theirs.join("partial.mp4"), b"not a video").unwrap();
    std::fs::create_dir(theirs.join("inner")).unwrap();
    std::fs::write(theirs.join("inner/kept"), b"kept").unwrap();
    let before = everything_under(&theirs);

    // As soon as the temporary folder is there, it is renamed and a link to their folder put at
    // its name.
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let swapper = {
        let (out, theirs, stop) = (c.out(), theirs.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let made = std::fs::read_dir(&out).unwrap().filter_map(|e| e.ok()).find(|e| {
                    e.file_name().to_string_lossy().starts_with(".av1opt-tmp-") && e.file_type().is_ok_and(|t| t.is_dir())
                });
                if let Some(made) = made {
                    let moved = out.join(format!("moved{}", made.file_name().to_string_lossy()));
                    std::fs::rename(made.path(), &moved).unwrap();
                    std::os::unix::fs::symlink(&theirs, made.path()).unwrap();
                    return Some((made.path(), moved));
                }
            }
            None
        })
    };
    let r = c.encode(&[&src], &[]);
    stop.store(true, Ordering::Relaxed);
    let (link, moved) = swapper.join().unwrap().expect("the temporary folder was never seen");

    // Either the encode's own bytes are the output and its record, or the run stops and says why.
    let out = c.out().join("a.mp4");
    if r.code == Some(0) {
        r.has("encoded 1, skipped 0, failed 0");
        assert_eq!(frames(&out), 144);
        assert_in_step(&out, &src, "1");
        let hash = Command::new("sha256sum").arg(&out).output().unwrap();
        let hash = String::from_utf8_lossy(&hash.stdout).split_whitespace().next().unwrap().to_string();
        let ledger = std::fs::read_to_string(c.dir.join("data/av1opt/ledger.jsonl")).unwrap();
        let record = ledger.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|v| v["output"].as_str() == out.to_str()).unwrap_or_else(|| panic!("no record of {}:\n{ledger}", out.display()));
        assert_eq!(record["output_sha256"].as_str(), Some(hash.as_str()), "{record}");
        // The renamed folder was the one av1opt worked in, and it removed it where it had gone.
        assert!(!moved.exists(), "{} was left", moved.display());
    } else {
        r.has("cannot hold the temporary folder");
        assert!(!out.exists());
    }
    // Nothing in their folder was written, removed or replaced.
    assert_eq!(everything_under(&theirs), before);
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn scenes_get_their_own_crf_and_a_killed_run_goes_on_where_it_stopped() {
    let c = Case::new("resume");
    let src = c.scenes_clip("s.mp4");
    let args = || {
        let mut a: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into(), "--scenes".into()];
        a.extend(SLOW.iter().map(Into::into));
        a.push(src.clone().into());
        a
    };
    let mut child = c.command().args(args()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(Running).unwrap();
    wait_until("the first finished chunk", 180, || entries(&c.out(), ".av1opt-work-").iter().any(|w| w.join("chunk00000.obu").exists()));
    // Killed outright, as by a power cut or the out-of-memory killer: its ffmpeg goes too.
    child.kill().unwrap();
    child.wait().unwrap();
    wait_until("ffmpeg to end with av1opt", 5, || ffmpegs_under(&c.dir).is_empty());
    assert!(!c.out().join("s.mp4").exists() && !c.out().join("s.av1opt.json").exists());
    // Touched meanwhile: its contents are what the chunks were made from.
    std::fs::File::options().write(true).open(&src).unwrap().set_modified(mtime(&src) + std::time::Duration::from_secs(3600)).unwrap();

    let r = c.av1opt(&args());
    r.ok().has("resuming earlier run: crf").has("another date than when its finished chunks were made").has("encoded 1, skipped 0, failed 0");
    let kept: u32 = r.err.split("resuming: ").nth(1).and_then(|t| t.split_whitespace().next()?.parse().ok()).unwrap_or_else(|| panic!("no chunk kept:\n{}", r.err));
    assert!((1..4).contains(&kept), "{kept} chunks kept");
    // The search was not run again.
    assert!(!r.err.contains("searching CRF"), "{}", r.err);

    let out = c.out().join("s.mp4");
    assert_eq!(frames(&out), 576);
    assert_in_step(&out, &src, "1");
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&src, "0:a:0"));
    let rep = c.report("s");
    assert_eq!(rep["mode"], "scenes");
    let chunks = rep["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 4, "{rep}");
    // Four kinds of picture do not all want the same CRF, and each chunk met the target.
    let crfs: Vec<f64> = chunks.iter().map(|ch| ch["crf"].as_f64().unwrap()).collect();
    assert!(crfs.iter().cloned().fold(0.0, f64::max) - crfs.iter().cloned().fold(99.0, f64::min) >= 3.0, "{crfs:?}");
    for ch in chunks {
        assert!(ch["vmaf"].as_f64().unwrap() > 92.0, "{ch}");
    }
    assert_eq!(chunks.iter().map(|ch| ch["frames"].as_u64().unwrap()).sum::<u64>(), 576);
    assert_eq!(c.outputs(), ["av1opt-log.tsv", "s.av1opt.json", "s.mp4"]);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn scenes_cut_by_the_frames_own_times_survive_a_kill_two_workers_matroska_and_fields() {
    let c = Case::new("own-times");
    // The four kinds of picture of `scenes_clip` on a clock that drifts: every 25th frame
    // stays a quarter longer, so no constant rate holds them all.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=6", "-f", "lavfi", "-i", "mandelbrot=s=640x360:r=24,trim=duration=6",
        "-f", "lavfi", "-i", "sierpinski=s=640x360:r=24:seed=1,trim=duration=6",
        "-f", "lavfi", "-i", "life=s=640x360:r=24:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=6",
        "-f", "lavfi", "-i", "sine=f=440:d=24",
        "-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[3:v]format=yuv420p[d];[a][b][c][d]concat=n=4:v=1:a=0,settb=1/90000,setpts='N*3750+floor(N/25)*900'[v]",
        "-map", "[v]", "-map", "4:a", "-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-video_track_timescale", "90000",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "aac", "-b:a", "64k", "d.mp4",
    ]);
    let src = c.videos().join("d.mp4");
    let want = frame_times(&src);
    assert_eq!(want.len(), 576);
    let furthest = |out: &Path| {
        let got = frame_times(out);
        assert_eq!(got.len(), want.len(), "{}", out.display());
        got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max)
    };

    // Two chunks at a time, killed after the first is done, then run again.
    let args = || {
        let mut a: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into(), "--scenes".into(), "--workers".into(), "2".into()];
        a.extend(SLOW.iter().map(Into::into));
        a.push(src.clone().into());
        a
    };
    let mut child = c.command().args(args()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(Running).unwrap();
    wait_until("the first finished chunk", 180, || entries(&c.out(), ".av1opt-work-").iter().any(|w| w.join("chunk00000.obu").exists()));
    child.kill().unwrap();
    child.wait().unwrap();
    wait_until("ffmpeg to end with av1opt", 5, || ffmpegs_under(&c.dir).is_empty());
    assert!(!c.out().join("d.mp4").exists());
    let r = c.av1opt(&args());
    r.ok().has("resuming earlier run: crf").has("encoded 1, skipped 0, failed 0");
    assert!(!r.err.contains("searching CRF"), "{}", r.err);
    let out = c.out().join("d.mp4");
    let worst = furthest(&out);
    assert!(worst < 0.00002, "a frame is {worst:.6} s from its place");
    assert_in_step(&out, &src, "1");
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&src, "0:a:0"));
    let rep = c.report("d");
    assert_eq!(rep["mode"], "scenes");
    assert!(rep["notes"].to_string().contains("scenes are cut and joined by the source's own timestamps"), "{rep}");
    let chunks = rep["chunks"].as_array().unwrap();
    assert_eq!((chunks.len(), chunks.iter().map(|ch| ch["frames"].as_u64().unwrap()).sum::<u64>()), (4, 576), "{rep}");
    assert_eq!(video(&out)["field_order"], "progressive");
    assert_eq!(c.outputs(), ["av1opt-log.tsv", "d.av1opt.json", "d.mp4"]);

    // Matroska counts in milliseconds: every frame within half of one.
    let mkv = c.dir.join("mkv");
    c.encode_into(&mkv, &[&src], &["--scenes", "--container", "mkv"]).ok().has("encoded 1,");
    let worst = furthest(&mkv.join("d.mkv"));
    assert!(worst < 0.00051, "a frame is {worst:.6} s from its place");
    assert_in_step(&mkv.join("d.mkv"), &src, "1");

    // Fields woven into frames, on such a clock too: the deinterlaced frames keep the
    // times the woven ones had.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=352x288:r=50:d=6", "-f", "lavfi", "-i", "mandelbrot=s=352x288:r=50,trim=duration=6", "-f", "lavfi", "-i", "sine=f=440:d=12",
        "-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[a][b]concat=n=2:v=1:a=0,tinterlace=interleave_top,fieldorder=tff,settb=1/90000,setpts='N*3600+floor(N/25)*900'[v]",
        "-map", "[v]", "-map", "2:a", "-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-video_track_timescale", "90000",
        "-c:v", "libx264", "-preset", "ultrafast", "-crf", "14", "-flags", "+ildct+ilme", "-x264opts", "tff=1", "-c:a", "aac", "-b:a", "64k", "fields.mp4",
    ]);
    let woven = c.videos().join("fields.mp4");
    assert_eq!(video(&woven)["field_order"], "tt");
    let il = c.dir.join("fields");
    c.encode_into(&il, &[&woven], &["--scenes"]).ok().has("shown twice): each keeps its own").has("encoded 1,");
    let (got, want) = (frame_times(&il.join("fields.mp4")), frame_times(&woven));
    assert_eq!((got.len(), want.len()), (300, 300));
    let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(worst < 0.00002, "a frame is {worst:.6} s from its place");
    assert_eq!(video(&il.join("fields.mp4"))["field_order"], "progressive");
    assert_eq!(c.report_in(&il, "fields")["mode"], "scenes");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn scenes_are_encoded_apart_only_where_the_samples_disagree() {
    let c = Case::new("auto");
    let uneven = c.scenes_clip("uneven.mp4");
    let even = c.clip("even.mp4", "320x180", 12);
    let r = c.encode(&[&uneven, &even], &["--scenes=auto"]);
    r.ok().has("encoded 2, skipped 0, failed 0");
    let rep = c.report("uneven");
    assert_eq!(rep["mode"], "scenes", "{}", r.err);
    let notes = |rep: &Value| rep["notes"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n");
    assert!(notes(&rep).contains("quality differs along the video") && notes(&rep).contains("each scene gets its own CRF"), "{rep}");
    assert_in_step(&c.out().join("uneven.mp4"), &uneven, "1");
    let rep = c.report("even");
    assert_eq!(rep["mode"], "whole");
    assert!(!notes(&rep).contains("quality differs"), "{rep}");
    assert!(entries(&c.out(), ".av1opt-").is_empty());

    // Without the setting the same video gets one CRF, the one its mean asks for. The whole
    // encode is then scored against the source, and the stretches that came out below the
    // floor are encoded again by themselves and put in place: every frame where it was,
    // the sound untouched.
    let whole = c.dir.join("whole");
    let r = c.encode_into(&whole, &[&uneven], &[]);
    r.ok().has("verifying: the whole video against its source").has("encoding again:").has("whole video as kept:");
    assert!(!r.err.contains("looking for the CRF that keeps it"), "{}", r.err);
    let rep = c.report_in(&whole, "uneven");
    assert_eq!(rep["mode"], "whole");
    assert!(notes(&rep).contains("a CRF per scene (--scenes) would even it out") && notes(&rep).contains("encoded again at CRF"), "{rep}");
    // The video's CRF is the highest that reached the mean.
    let chosen = rep["crf"].as_f64().unwrap();
    let trials = rep["search"].as_array().unwrap();
    assert!(trials.iter().all(|t| t["crf"].as_f64().unwrap() <= chosen || t["mean_vmaf"].as_f64().unwrap() < 93.0), "{rep}");
    let w = &rep["whole"];
    let stretches = w["stretches"].as_array().unwrap();
    assert!(!stretches.is_empty(), "{rep}");
    for st in stretches {
        assert!(st["crf"].as_f64().unwrap() < chosen, "{rep}");
        // (Stretches above the floor are encoded again only to bring the mean up.)
        assert!(st["vmaf_before"].as_f64().unwrap() < 89.0 || st["for_mean"] == true, "{rep}");
        assert!(st["vmaf"].as_f64().unwrap() >= 89.0 || st["out_of_reach"] == true, "{rep}");
    }
    assert!(w["lowest_vmaf"].as_f64().unwrap() > w["lowest_before"].as_f64().unwrap(), "{rep}");
    assert!(stretches.iter().any(|st| st["out_of_reach"] == true) || w["lowest_vmaf"].as_f64().unwrap() >= 89.0, "{rep}");
    assert_eq!(rep["mean_vmaf"], w["mean_vmaf"]);
    // Encoded once, then repaired: no first CRF, and the length the stretches are part of.
    assert!(rep.get("first_crf").is_none(), "{rep}");
    let secs = rep["video_secs"].as_f64().unwrap();
    assert!(stretches.iter().map(|st| st["secs"].as_f64().unwrap()).sum::<f64>() < secs + 0.1, "{rep}");
    let out = whole.join("uneven.mp4");
    let (got, want) = (frame_times(&out), frame_times(&uneven));
    assert_eq!(got.len(), want.len());
    let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(worst < 0.00002, "a frame is {worst:.6} s from its place");
    assert_in_step(&out, &uneven, "1");
    assert_eq!(packets_md5(&out, "0:a:0"), packets_md5(&uneven, "0:a:0"));
    assert_eq!(video(&out)["field_order"], "progressive");
    assert_eq!(c.outputs_in(&whole), ["av1opt-log.tsv", "uneven.av1opt.json", "uneven.mp4"]);

    // An easy half and a hard one with every sixth frame left out, in a Matroska file whose
    // header names a constant rate all the same: that scenes can't be cut apart at it shows
    // only once they have been looked for. With frames that stay twice as long as others,
    // a chunk's score would not be what is seen either: one CRF it is, held down for the
    // worst sample too.
    // (Colour bars that stand still: a sample of them has to score 8 above one of the hard
    // half for the worst of the two to lie 4 below their mean.)
    let halves = [
        "-f", "lavfi", "-i", "smptebars=s=640x360:r=24:d=12",
        "-f", "lavfi", "-i", "life=s=640x360:r=24:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=12",
        "-f", "lavfi", "-i", "sine=f=440:d=24",
    ];
    let x264 = ["-map", "[v]", "-map", "2:a", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "-c:a", "aac", "-b:a", "64k"];
    let joined = "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[a][b]concat=n=2:v=1:a=0";
    c.ffmpeg(&[&halves[..], &["-filter_complex", &format!("{joined},select='mod(n,6)'[v]"), "-fps_mode", "vfr"], &x264[..], &["gaps.mkv"]].concat());
    let gaps = c.videos().join("gaps.mkv");
    let late = c.dir.join("late");
    let r = c.encode_into(&late, &[&gaps], &["--scenes=auto"]);
    // What verification then makes of it is not this test's matter: its spot check of the
    // hard half reads within a fraction of a point of the line.
    r.has("each scene gets its own CRF").has("frames come at uneven times").has("looking for the CRF that keeps it at 90 or above").has("to keep the worst sample at VMAF 90");
    assert!(entries(&late, ".av1opt-").is_empty());

    // The same two halves with every frame there, each 25th staying a quarter longer: the
    // clock of a camera that drifts. At any constant rate some frames would be dropped and
    // others shown twice. Each scene still gets its CRF, cut and joined by the frames' own
    // times: every one of them is where it was, to the tick, and the sound as it was.
    c.ffmpeg(&[
        &halves[..],
        &["-filter_complex", &format!("{joined},settb=1/90000,setpts='N*3750+floor(N/25)*900'[v]"), "-fps_mode", "passthrough", "-enc_time_base", "1:90000", "-video_track_timescale", "90000"],
        &x264[..],
        &["drift.mp4"],
    ].concat());
    let drift = c.videos().join("drift.mp4");
    let own = c.dir.join("own");
    let r = c.encode_into(&own, &[&drift], &["--scenes=auto"]);
    r.ok().has("each scene gets its own CRF").has("fps 2 of 576 would be dropped and 7 shown twice): each keeps its own");
    let rep = c.report_in(&own, "drift");
    assert_eq!(rep["mode"], "scenes", "{rep}");
    assert!(rep["notes"].to_string().contains("scenes are cut and joined by the source's own timestamps"), "{rep}");
    assert_eq!(rep["chunks"].as_array().unwrap().iter().map(|ch| ch["frames"].as_u64().unwrap()).sum::<u64>(), 576, "{rep}");
    let (got, want) = (frame_times(&own.join("drift.mp4")), frame_times(&drift));
    assert_eq!((got.len(), want.len()), (576, 576));
    let worst = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
    assert!(worst < 0.00002, "a frame is {worst:.6} s from its place");
    assert_in_step(&own.join("drift.mp4"), &drift, "1");
    assert_eq!(packets_md5(&own.join("drift.mp4"), "0:a:0"), packets_md5(&drift, "0:a:0"));
    assert!(verify_scores(&rep).iter().all(|v| *v >= 89.0), "{rep}");
    assert!(entries(&own, ".av1opt-").is_empty());

    // Three hard seconds between the two samples (at 5.5 s and 16.5 s) and inside the spot
    // check at 13 s, in a video whose frames stay for unequal times, so that spot checks are
    // what it gets: the samples agree, the spot check fails, its stretch becomes a sample, and
    // the second encode at the CRF found with it stands.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=13",
        "-f", "lavfi", "-i", "life=s=640x360:r=24:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=3",
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=24:d=8",
        "-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[a][b][c]concat=n=3:v=1:a=0,select='mod(n,6)'[v]",
        "-map", "[v]", "-fps_mode", "vfr", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "12", "hidden.mkv",
    ]);
    let again = c.dir.join("again");
    let r = c.encode_into(&again, &[&c.videos().join("hidden.mkv")], &["--scenes=auto"]);
    r.ok().has("encoded 1,").has("a stretch the samples missed: searching again with it as a sample");
    let rep = c.report_in(&again, "hidden");
    assert_eq!(rep["mode"], "whole");
    assert!(notes(&rep).contains("encoded a second time, after a spot check at"), "{rep}");
    assert!(verify_scores(&rep).iter().all(|v| *v >= 89.0), "{rep}");
    // The CRF in the report is the one of the encode that was kept, and among its trials.
    let chosen = rep["crf"].as_f64().unwrap();
    let first: f64 = r.err.split("chose crf ").nth(1).and_then(|t| t.split_whitespace().next()?.parse().ok()).unwrap();
    assert!(chosen < first, "CRF {chosen} after {first}");
    // And the report says the first too, for the page to tell both.
    assert!(rep["first_crf"].as_f64().is_some_and(|f| (f - first).abs() < 0.01), "{rep}");
    assert_eq!(c.outputs_in(&again), ["av1opt-log.tsv", "hidden.av1opt.json", "hidden.mp4"]);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_stopped_encode_leaves_nothing_half_done_and_its_trials_are_remembered() {
    let c = Case::new("stopped");
    let src = c.clip("s.mp4", "640x360", 24);
    let args = |extra: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into()];
        a.extend(SLOW.iter().map(Into::into));
        a.extend(extra.iter().map(Into::into));
        a.push(src.clone().into());
        a
    };
    let mut child = c.command().args(args(&[])).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(Running).unwrap();
    let this_run = format!(".av1opt-tmp-{}-", child.id());
    wait_until("the encode to start writing", 180, || entries(&c.out(), &this_run).iter().any(|tmp| std::fs::metadata(tmp.join("partial.mp4")).is_ok_and(|m| m.len() > 0)));
    // Ctrl-C in a terminal reaches av1opt and ffmpeg alike; `kill` reaches av1opt only.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let status = child.wait().unwrap();
    assert!(!status.success());
    wait_until("ffmpeg to end with av1opt", 5, || ffmpegs_under(&c.dir).is_empty());
    assert!(c.outputs().iter().all(|n| n.starts_with(".av1opt-tmp-")), "{:?}", c.outputs());

    // The next run clears the leftovers away, reuses the trials and finishes.
    let r = c.av1opt(&args(&[]));
    r.ok().has("encoded 1, skipped 0, failed 0");
    // Trials are found by how they are shown: if no line looked like one, this would pass
    // having checked nothing.
    let trials: Vec<&str> = r.err.lines().filter(|l| l.trim_start().starts_with("crf ")).collect();
    assert!(!trials.is_empty() && trials.iter().all(|l| l.contains("(measured earlier)")), "a trial was measured again:\n{}", r.err);
    assert_eq!(c.outputs(), ["av1opt-log.tsv", "s.av1opt.json", "s.mp4"]);
    assert_eq!(frames(&c.out().join("s.mp4")), 576);
    assert_in_step(&c.out().join("s.mp4"), &src, "1");

    // Asked to, every trial is measured again; the answer is the same or next to it.
    let crf = c.report("s")["crf"].as_f64().unwrap();
    let r = c.av1opt(&args(&["--overwrite", "--fresh-search"]));
    r.ok().has("encoded 1, skipped 0, failed 0");
    assert!(!r.err.contains("measured earlier"), "{}", r.err);
    assert!((c.report("s")["crf"].as_f64().unwrap() - crf).abs() <= 1.0, "{} then {crf}", c.report("s")["crf"]);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_output_takes_its_originals_place_and_gives_it_back() {
    let c = Case::new("replace");
    c.clip("plain.mp4", "320x180", 4);
    std::fs::create_dir_all(c.videos().join("films")).unwrap();
    c.ffmpeg(&["-i", "plain.mp4", "-c", "copy", "films/movie.mkv"]);
    std::fs::remove_file(c.videos().join("plain.mp4")).unwrap();
    let src = c.videos().join("films/movie.mkv");
    let original = std::fs::read(&src).unwrap();
    c.encode(&[&c.videos()], &[]).ok().has("encoded 1,");
    let out = c.out().join("films/movie.mp4");
    let encoded = std::fs::read(&out).unwrap();
    let trash = c.dir.join("data/Trash/files");
    let out_arg = c.out();
    let replace = |extra: &[&str]| {
        // The originals' folder is named too: a report is not followed out of the folders given.
        let mut a: Vec<std::ffi::OsString> = vec!["replace".into(), out_arg.clone().into(), c.videos().into()];
        a.extend(extra.iter().map(Into::into));
        c.av1opt(&a)
    };

    // Without --apply it only says what it would do.
    replace(&[]).ok();
    assert_eq!((std::fs::read(&src).unwrap(), std::fs::read(&out).unwrap()), (original.clone(), encoded.clone()));
    assert!(entries(&trash, "").is_empty());

    // Applied: the AV1 file sits where the original was, under its name with the new
    // ending; the original is in the trash, whole.
    replace(&["--apply"]).ok();
    let placed = c.videos().join("films/movie.mp4");
    assert_eq!(std::fs::read(&placed).unwrap(), encoded);
    assert!(!src.exists() && !out.exists());
    assert_eq!(std::fs::read(trash.join("movie.mkv")).unwrap(), original);
    assert_eq!(video(&placed)["codec_name"], "av1");
    // A second go has nothing left to do and changes nothing.
    replace(&["--apply"]);
    assert_eq!(std::fs::read(&placed).unwrap(), encoded);
    assert_eq!(entries(&trash, "").len(), 1);

    // And back: both files where they were, byte for byte, the trash empty.
    replace(&["--undo", "--apply"]).ok();
    assert_eq!((std::fs::read(&src).unwrap(), std::fs::read(&out).unwrap()), (original, encoded));
    assert!(!placed.exists());
    assert!(entries(&trash, "").is_empty(), "{:?}", entries(&trash, ""));
    // After that it can be replaced again.
    replace(&["--apply"]).ok();
    assert!(placed.exists() && !src.exists());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn replace_goes_by_the_record_and_otherwise_only_by_reports_nobody_else_could_have_put_there() {
    use std::os::unix::fs::PermissionsExt;
    let c = Case::new("replace-record-wins");
    let src = c.clip("a.mkv", "320x180", 2);
    let original = std::fs::read(&src).unwrap();
    c.encode(&[&c.videos()], &[]).ok().has("encoded 1,");
    let (out, report, placed) = (c.out().join("a.mp4"), c.out().join("a.av1opt.json"), c.videos().join("a.mp4"));
    let encoded = std::fs::read(&out).unwrap();
    let junk = || vec![b'j'; encoded.len()];
    let replace = |extra: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec!["replace".into(), c.out().into(), c.videos().into()];
        a.extend(extra.iter().map(Into::into));
        c.av1opt(&a)
    };
    let untouched = || {
        assert_eq!(std::fs::read(&src).unwrap(), original);
        assert!(!placed.exists());
    };

    // A second report for the same original, a copy of the genuine one naming a file of the
    // stated size that sorts first: the record knows which output av1opt made.
    let mut planted: Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    planted["output"] = c.out().join("0.mp4").to_string_lossy().into();
    std::fs::write(c.out().join("0.av1opt.json"), planted.to_string()).unwrap();
    std::fs::write(c.out().join("0.mp4"), junk()).unwrap();
    replace(&["--apply"]).ok().has("av1opt's record says").has("not to this output").has("1 original replaced");
    assert_eq!(std::fs::read(&placed).unwrap(), encoded);
    assert_eq!(std::fs::read(c.out().join("0.mp4")).unwrap(), junk());
    replace(&["--undo", "--apply"]).ok();
    for name in ["0.av1opt.json", "0.mp4"] {
        std::fs::remove_file(c.out().join(name)).unwrap();
    }
    untouched();

    // The output swapped for a file of its size: all of it is compared with the record, though
    // the originals' folder is named.
    std::fs::rename(&out, c.out().join("kept")).unwrap();
    std::fs::write(&out, junk()).unwrap();
    let run = replace(&["--apply"]);
    assert_ne!(run.code, Some(0), "{}", run.err);
    run.has("the output is not the file av1opt made: its contents differ");
    untouched();
    std::fs::remove_file(&out).unwrap();
    std::fs::rename(c.out().join("kept"), &out).unwrap();

    // Not on record, in a folder anyone can write to: the report could be anybody's.
    std::fs::remove_file(c.dir.join("data/av1opt/ledger.jsonl")).unwrap();
    std::fs::set_permissions(c.out(), std::fs::Permissions::from_mode(0o777)).unwrap();
    replace(&["--apply"]).ok().has("av1opt has no record of this pair").has("other users can write to its folder").has("add --trust-reports").has("0 originals replaced");
    untouched();
    // In a folder only its user can write to, the user's own report is followed.
    std::fs::set_permissions(c.out(), std::fs::Permissions::from_mode(0o755)).unwrap();
    replace(&[]).ok().has("1 output can take its original's place");
    // And where others could write, on the user's word.
    std::fs::set_permissions(c.out(), std::fs::Permissions::from_mode(0o777)).unwrap();
    replace(&["--apply", "--trust-reports"]).ok().has("1 original replaced");
    assert_eq!(std::fs::read(&placed).unwrap(), encoded);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_source_completed_after_its_encode_is_not_replaced_and_one_only_touched_is() {
    use std::os::unix::fs::FileExt;
    const MEGABYTE: usize = 1 << 20;
    let c = Case::new("hole");
    let src = c.clip("a.mp4", "320x180", 4);
    // A download that has allocated its file: what it has not got yet reads as zeros. Players
    // and ffmpeg stop at the end of the video, so the encode goes through as it would for a
    // file whose missing part they cannot tell from the rest.
    let mut original = std::fs::read(&src).unwrap();
    original.resize(original.len() + 8 * MEGABYTE, 0);
    std::fs::write(&src, &original).unwrap();
    c.encode(&[&src], &[]).ok().has("encoded 1,");
    assert!(c.report("a")["source_hash"].is_string(), "{}", c.report("a"));
    let encoded = std::fs::read(c.out().join("a.mp4")).unwrap();
    let trash = c.dir.join("data/Trash/files");
    let out_arg = c.out();
    let replace = |extra: &[&str]| {
        // The originals' folder is named too: a report is not followed out of the folders given.
        let mut a: Vec<std::ffi::OsString> = vec!["replace".into(), out_arg.clone().into(), c.videos().into()];
        a.extend(extra.iter().map(Into::into));
        c.av1opt(&a)
    };
    let later = mtime(&src) + std::time::Duration::from_secs(3600);

    // The rest arrives: same size, a new date, and none of it where the samples are taken (the
    // first and the last megabyte and the one in the middle).
    let hole = (original.len() - 3 * MEGABYTE) as u64;
    assert!(hole as usize > original.len() / 2 + MEGABYTE);
    let file = std::fs::File::options().write(true).open(&src).unwrap();
    file.write_all_at(&vec![0xab; MEGABYTE], hole).unwrap();
    file.set_modified(later).unwrap();
    let completed = std::fs::read(&src).unwrap();
    for extra in [&["--apply"][..], &["--apply", "--accept-changed-date"][..]] {
        replace(extra).ok().has("reading all of").has("the original changed since the encode");
        assert_eq!(std::fs::read(&src).unwrap(), completed);
        assert!(entries(&trash, "").is_empty(), "{:?}", entries(&trash, ""));
    }

    // The same bytes as were encoded under another date: only touched, or copied without its
    // dates. It is the file that was encoded.
    file.write_all_at(&vec![0; MEGABYTE], hole).unwrap();
    file.set_modified(later + std::time::Duration::from_secs(60)).unwrap();
    replace(&["--apply"]).ok().has("1 original");
    assert_eq!(std::fs::read(&src).unwrap(), encoded, "the output took its place");
    assert_eq!(std::fs::read(trash.join("a.mp4")).unwrap(), original);
}

/// Every file below `dir` with its size and modification time.
fn snapshot(dir: &Path) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
    let mut all = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let m = e.metadata().unwrap();
            if m.is_dir() {
                todo.push(e.path());
            }
            all.push((e.path(), if m.is_dir() { 0 } else { m.len() }, m.modified().unwrap()));
        }
    }
    all.sort();
    all
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn scan_sorts_a_folder_into_candidates_and_touches_nothing() {
    let c = Case::new("scan");
    c.clip("big.mp4", "640x360", 12);
    std::fs::create_dir_all(c.videos().join("sub")).unwrap();
    c.ffmpeg(&["-i", "big.mp4", "-c:v", "libsvtav1", "-preset", "12", "-crf", "45", "-c:a", "copy", "sub/done.mp4"]);
    std::fs::write(c.videos().join("sub/broken.mkv"), vec![7u8; 30_000]).unwrap();
    std::fs::write(c.videos().join("notes.txt"), "not a video").unwrap();
    let before = snapshot(&c.videos());

    let csv = c.dir.join("scan.csv");
    let r = c.av1opt(&["scan".as_ref(), c.videos().as_os_str(), "--csv".as_ref(), csv.as_os_str()]);
    r.ok().has("1 candidates").has("skip: already AV1");
    assert_eq!(snapshot(&c.videos()), before);

    let text = std::fs::read_to_string(&csv).unwrap();
    let mut rows = text.lines();
    let header: Vec<&str> = rows.next().unwrap().split(',').collect();
    let col = |name: &str| header.iter().position(|h| *h == name).unwrap_or_else(|| panic!("no column {name}"));
    let rows: Vec<Vec<&str>> = rows.map(|l| l.split(',').collect()).collect();
    let row = |file: &str| rows.iter().find(|r| r[col("path")].ends_with(file)).unwrap_or_else(|| panic!("{file} is not in:\n{text}"));
    assert_eq!(rows.len(), 3, "{text}");
    let big = row("big.mp4");
    assert_eq!((big[col("verdict")], big[col("codec")], big[col("width")], big[col("audio_streams")]), ("candidate", "h264", "640", "1"));
    let (size, likely, low, high): (u64, u64, u64, u64) =
        (big[col("size_bytes")].parse().unwrap(), big[col("est_size_likely")].parse().unwrap(), big[col("est_size_low")].parse().unwrap(), big[col("est_size_high")].parse().unwrap());
    assert!(low <= likely && likely <= high && high < size, "{big:?}");
    assert_eq!(row("done.mp4")[col("verdict")], "skip: already AV1");
    // One line a spreadsheet can show, without the demuxer's detail or the path again.
    assert_eq!((row("broken.mkv")[col("verdict")], row("broken.mkv")[col("error")]), ("skip: unreadable", "ffprobe: Invalid data found when processing input"));

    // What to encode in the hours there are: the candidate, and nothing when it cannot fit.
    let list = c.dir.join("tonight.txt");
    let r = c.av1opt(&["scan".as_ref(), c.videos().as_os_str(), "--hours".as_ref(), "8".as_ref(), "--list".as_ref(), list.as_os_str()]);
    r.ok().has("== Most saved in 8.0 h of encoding ==").has("1 video, about");
    assert_eq!(std::fs::read_to_string(&list).unwrap(), format!("{}\n", c.videos().join("big.mp4").display()));
    let r = c.av1opt(&["scan".as_ref(), c.videos().as_os_str(), "--hours".as_ref(), "0.0001".as_ref(), "--list".as_ref(), list.as_os_str()]);
    r.ok().has("no candidate fits: the shortest takes about");
    assert_eq!(std::fs::read_to_string(&list).unwrap(), "");
    assert_eq!(snapshot(&c.videos()), before);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn duplicates_are_grouped_with_the_copy_worth_keeping_first() {
    let c = Case::new("dups");
    std::fs::create_dir_all(c.videos().join("sub")).unwrap();
    let x264 = ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p"];
    let make = |args: &[&str], out: &str| {
        let mut a: Vec<&str> = args.to_vec();
        a.extend(x264);
        a.push(out);
        c.ffmpeg(&a);
    };
    // A minute each, so the frames compared reach well into the video.
    make(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=60", "-crf", "20"], "a.mp4");
    make(&["-i", "a.mp4", "-vf", "scale=160:90", "-crf", "30"], "sub/a-small.mkv");
    make(&["-i", "a.mp4", "-t", "30", "-crf", "22"], "sub/a-start.mp4");
    make(&["-ss", "25", "-i", "a.mp4", "-crf", "22"], "sub/a-end.mp4");
    make(&["-f", "lavfi", "-i", "mandelbrot=s=320x180:r=24,trim=duration=60", "-crf", "20"], "b.mp4");
    std::fs::copy(c.videos().join("b.mp4"), c.videos().join("sub/b-copy.mp4")).unwrap();
    make(&["-f", "lavfi", "-i", "sierpinski=s=320x180:r=24:seed=1,trim=duration=60", "-crf", "20"], "alone.mp4");
    let before = snapshot(&c.videos());

    let json = c.dir.join("dups.json");
    let run = || c.av1opt(&["dups".as_ref(), c.videos().as_os_str(), "--json".as_ref(), json.as_os_str()]);
    run().ok().has("2 groups of the same video: 2 spare copies").has("2 pairs sharing only a start or an ending");
    assert_eq!(snapshot(&c.videos()), before);
    let d: Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    let name = |i: &Value| d["files"][i.as_u64().unwrap() as usize]["path"].as_str().unwrap().rsplit("/videos/").next().unwrap().to_string();
    let mut groups: Vec<(String, Vec<String>, String)> = d["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["kind"].as_str().unwrap().to_string(), g["members"].as_array().unwrap().iter().map(name).collect(), g["reason"].as_str().unwrap().to_string()))
        .collect();
    groups.sort();
    let g = |kind: &str, members: &[&str], reason: &str| (kind.to_string(), members.iter().map(|m| m.to_string()).collect::<Vec<_>>(), reason.to_string());
    assert_eq!(
        groups,
        [
            // The copy to keep comes first; cut copies are paired with it, not with a spare.
            g("same", &["a.mp4", "sub/a-small.mkv"], "highest resolution"),
            g("same", &["b.mp4", "sub/b-copy.mp4"], "identical files, first by name"),
            g("same_end", &["a.mp4", "sub/a-end.mp4"], "longest"),
            g("same_start", &["a.mp4", "sub/a-start.mp4"], "longest"),
        ]
    );
    assert!(d["files"].as_array().unwrap().iter().all(|f| !f["path"].as_str().unwrap().ends_with("alone.mp4")));
    assert_eq!(d["stats"]["fresh"], 7);
    // The second look reads no frame again.
    run().ok().has("0 fingerprinted now");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_benchmark_ranks_settings_remembers_its_encodes_and_tunes_the_encoder() {
    let c = Case::new("bench");
    c.clip("a.mp4", "320x180", 12);
    c.ffmpeg(&["-f", "lavfi", "-i", "mandelbrot=s=320x180:r=24,trim=duration=12", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "b.mp4"]);
    let json = c.dir.join("bench.json");
    let before = snapshot(&c.videos());
    let run = |extra: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec!["bench".into(), c.videos().into()];
        a.extend(["--presets", "8,10", "--params", "tune=0", "--samples", "1", "--sample-secs", "2", "--json"].iter().map(Into::into));
        a.push(json.clone().into());
        a.extend(extra.iter().map(Into::into));
        c.av1opt(&a)
    };
    run(&[]).ok().has("3 settings on 2 videos at VMAF 93");
    assert_eq!(snapshot(&c.videos()), before);
    let b: Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    // The default settings are measured too, as what the others are compared with.
    let configs: Vec<(u64, &str)> = b["configs"].as_array().unwrap().iter().map(|k| (k["preset"].as_u64().unwrap(), k["params"].as_str().unwrap())).collect();
    assert_eq!(configs, [(5, "tune=0"), (8, "tune=0"), (10, "tune=0")]);
    assert_eq!(b["videos"].as_array().unwrap().len(), 2);
    let rows = b["summaries"][0]["rows"].as_array().unwrap();
    assert_eq!((rows[0]["size"].as_f64(), rows[0]["time"].as_f64()), (Some(1.0), Some(1.0)));
    // A faster preset takes less time for the same quality, and every setting was measured.
    assert!(rows[2]["time"].as_f64().unwrap() < 1.0, "{rows:?}");
    assert!(rows.iter().all(|r| r["missing"] == 0), "{rows:?}");
    let fresh = b["fresh"].as_u64().unwrap();
    assert!(fresh >= 6 && b["cached"] == 0, "{fresh} fresh, {} cached", b["cached"]);

    // A second run measures nothing again, and --save makes `encode --tuned` use the pick.
    run(&["--save", "fastest"]).ok().has("from earlier runs").has("`av1opt encode --tuned` uses");
    let b: Value = serde_json::from_slice(&std::fs::read(&json).unwrap()).unwrap();
    assert_eq!((b["fresh"].as_u64(), b["cached"].as_u64()), (Some(0), Some(fresh)));
    let tuning_file = c.dir.join("data/av1opt/tuning.json");
    let tuning: Value = serde_json::from_slice(&std::fs::read(&tuning_file).unwrap()).unwrap();
    // A class the default settings win has no entry, and is encoded with the default.
    let pick = tuning["classes"]["sd"]["preset"].as_u64().unwrap_or(5);
    let encode = |c: &Case, extra: &str| {
        let out = c.dir.join(extra);
        let r = c.av1opt(&["encode".as_ref(), "-o".as_ref(), out.as_os_str(), "--tuned".as_ref(), "--samples".as_ref(), "2".as_ref(), "--sample-secs".as_ref(), "2".as_ref(), c.videos().join("a.mp4").as_os_str()]);
        let report = c.report_in(&out, "a");
        (r, report)
    };
    let (r, report) = encode(&c, "tuned");
    r.ok().has("encoded 1,");
    assert_eq!(report["preset"].as_u64(), Some(pick));
    // The pick above may well be the default, which an encode not told --tuned uses too: a
    // tuning written by hand, unlike the default in both preset and parameters, shows that
    // --tuned takes both from it.
    std::fs::write(&tuning_file, r#"{"format":1,"classes":{"sd":{"preset":9,"params":"tune=0:enable-qm=1","size":1.0,"time":0.5,"videos":2,"target_vmaf":93.0,"made":1}}}"#).unwrap();
    let (r, report) = encode(&c, "by-hand");
    r.ok().has("encoded 1,");
    assert_eq!((report["preset"].as_u64(), report["svt_params"].as_str()), (Some(9), Some("tune=0:enable-qm=1")), "{report}");

    // The default of an earlier version, saved as if it had won: it is passed over, and said so.
    std::fs::write(&tuning_file, r#"{"format":1,"classes":{"sd":{"preset":6,"params":"tune=0","size":1.0,"time":1.0,"videos":2,"target_vmaf":93.0,"made":1}}}"#).unwrap();
    let (r, report) = encode(&c, "stale");
    r.ok().has("encoded 1,").has("tuned settings for 720p and below are not used").has("av1opt bench");
    assert_eq!(report["preset"].as_u64(), Some(5));
}

impl Case {
    /// A program named ffmpeg that runs `body` in bash and then does what the real one does
    /// (`$real` in `body`): the way to see, or spoil, what av1opt asks of ffmpeg.
    fn stand_in_ffmpeg(&self, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.dir.join("bin/ffmpeg");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/bash\nreal='{}'\n{body}\nexec \"$real\" \"$@\"\n", ffmpeg_bin())).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }
}

fn is_av1_of(out: &Path, src: &Path) {
    assert_eq!(video(out)["codec_name"], "av1", "{}", out.display());
    assert_eq!(frames(out), frames(src), "{}", out.display());
}

fn made_from(report: &Value, src: &Path) {
    assert_eq!(report["input"].as_str().map(Path::new), Some(std::fs::canonicalize(src).unwrap().as_path()), "{report}");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_folder_that_is_its_own_output_keeps_its_originals_and_encodes_the_rest() {
    let c = Case::new("ownfolder");
    let dir = c.videos();
    let (a_mkv, a_mp4, b_mkv) = (c.clip("a.mkv", "320x180", 4), c.clip("a.mp4", "320x180", 4), c.clip("b.mkv", "320x180", 4));
    let originals: Vec<(&PathBuf, Vec<u8>)> = [&a_mkv, &a_mp4, &b_mkv].map(|p| (p, std::fs::read(p).unwrap())).into();
    let (b_mp4, b_report) = (dir.join("b.mp4"), dir.join("b.av1opt.json"));
    // Both of the pair are turned away in every run, and no original has changed after it.
    let pair_refused = |r: &Run| {
        assert_eq!(r.code, Some(3), "{}", r.err);
        r.has(&format!("FAILED: its output would take the place of another input, {}", a_mp4.display()));
        r.has("FAILED: the output would be written over this same video, so nothing was written; choose another output folder");
        for (path, bytes) in &originals {
            assert!(std::fs::read(path).unwrap() == *bytes, "{} changed", path.display());
        }
    };

    for first_run in [&[][..], &["--overwrite"]] {
        let r = c.encode_into(&dir, &[&dir], first_run);
        pair_refused(&r);
        r.has("encoded 1, skipped 0, failed 2, already done 0");
        is_av1_of(&b_mp4, &b_mkv);
        made_from(&c.report_in(&dir, "b"), &b_mkv);
        let encoded = std::fs::read(&b_mp4).unwrap();

        // The encode now lies among the videos: its source is done, and it is no new work.
        let r = c.encode_into(&dir, &[&dir], &[]);
        pair_refused(&r);
        r.has("encoded 0, skipped 1, failed 2, already done 1").has(&format!("already done: {}", b_mp4.display()));
        r.has(&format!("skipped: {} is the encode of {} from an earlier run", b_mp4.display(), std::fs::canonicalize(&b_mkv).unwrap().display()));
        assert!(std::fs::read(&b_mp4).unwrap() == encoded, "the earlier encode changed");

        // Told to overwrite, the encode is still an input of this run and is not written over.
        let r = c.encode_into(&dir, &[&dir], &["--overwrite"]);
        pair_refused(&r);
        r.has("encoded 0, skipped 1, failed 3, already done 0").has(&format!("its output would take the place of another input, {}", b_mp4.display()));
        assert!(std::fs::read(&b_mp4).unwrap() == encoded, "the earlier encode changed");

        std::fs::remove_file(&b_mp4).unwrap();
        std::fs::remove_file(&b_report).unwrap();
    }
    assert!(entries(&dir, ".av1opt-").is_empty(), "{:?}", entries(&dir, ".av1opt-"));
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn two_inputs_with_one_output_name_leave_the_output_to_the_first_under_overwrite() {
    let c = Case::new("twins");
    let first = c.clip("e.mkv", "320x180", 4);
    // Another length than the first, so that the output shows whose it is.
    c.ffmpeg(&["-f", "lavfi", "-i", "testsrc2=s=320x180:r=25:d=5", "-f", "lavfi", "-i", "sine=f=440:d=5", "-c:v", "mpeg4", "-q:v", "3", "-c:a", "libmp3lame", "-b:a", "128k", "e.avi"]);
    let second = c.videos().join("e.avi");
    let before = (std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());

    let r = c.encode(&[&first, &second], &["--overwrite"]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("encoded 1, skipped 0, failed 1, already done 0");
    r.has(&format!("FAILED: its output is also that of another input, {}; give one of them another output folder", first.display()));
    is_av1_of(&c.out().join("e.mp4"), &first);
    made_from(&c.report("e"), &first);
    assert_eq!(c.outputs(), ["av1opt-log.tsv", "e.av1opt.json", "e.mp4"]);
    assert!((std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap()) == before, "a source changed");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_output_whose_report_was_deleted_is_left_alone_as_not_verified() {
    let c = Case::new("noreport");
    let src = c.clip("a.mp4", "320x180", 4);
    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0, already done 0");
    let out = c.out().join("a.mp4");
    let (bytes, made) = (std::fs::read(&out).unwrap(), mtime(&out));
    std::fs::remove_file(c.out().join("a.av1opt.json")).unwrap();

    let r = c.encode(&[&src], &[]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("encoded 0, skipped 0, failed 0, already done 0, not verified 1").has(&format!("{} exists, not made by this run: not verified, left alone", out.display()));
    assert!(std::fs::read(&out).unwrap() == bytes && mtime(&out) == made, "the output was written again");
    assert_eq!(c.outputs(), ["a.mp4", "av1opt-log.tsv"]);
    // One encode in the history: the second run did not make another.
    let history = std::fs::read_to_string(c.dir.join("data/av1opt/history.jsonl")).unwrap();
    assert_eq!(history.lines().count(), 1, "{history}");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_memory_cap_reaches_ffmpeg_as_written_and_a_bad_one_is_refused() {
    let c = Case::new("memcap");
    let src = c.clip("m.mp4", "320x180", 2);
    let seen = c.dir.join("cap");
    // av1opt's own calls start this way, and only they run under the cap. What the kernel
    // holds this process to is written down; nothing needs encoding to know that.
    let ffmpeg = c.stand_in_ffmpeg(&format!(
        "if [ \"$2\" = -nostdin ]; then cat \"/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)/memory.max\" > '{}'; exit 1; fi",
        seen.display()
    ));
    let ffmpeg = ffmpeg.to_str().unwrap();

    for bad in ["garbage", "0", "12X"] {
        let r = c.encode(&[&src], &["--ffmpeg", ffmpeg, "--memory-limit", bad]);
        assert_eq!(r.code, Some(2), "{bad}: {}", r.err);
        r.has("a memory cap is auto, none, infinity, or an amount such as 12G, 1.5G, 800M or 40%");
        assert!(!seen.exists(), "{bad} got as far as ffmpeg");
    }
    assert!(c.outputs().is_empty(), "{:?}", c.outputs());

    let memory_kb: f64 = std::fs::read_to_string("/proc/meminfo").unwrap().lines().find_map(|l| l.strip_prefix("MemTotal:")?.trim().strip_suffix("kB")?.trim().parse().ok()).unwrap();
    let share = |percent: f64| memory_kb * 1024.0 * percent / 100.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let scenes: &[&str] = &["--scenes", "--workers", "2"];
    for (cap, extra, bytes) in [
        ("1.5G", &[][..], 1536.0 * MIB),
        ("800m", &[], 800.0 * MIB),
        ("40%", &[], share(40.0)),
        // Workers share the cap only as chunks run side by side; this first run is alone.
        ("1.5g", scenes, 1536.0 * MIB),
        ("50.5%", scenes, share(50.5)),
    ] {
        let _ = std::fs::remove_file(&seen);
        let mut args = vec!["--ffmpeg", ffmpeg, "--memory-limit", cap];
        args.extend(extra);
        let r = c.encode(&[&src], &args);
        assert!(!r.err.contains("a memory cap is"), "{cap}: {}", r.err);
        // Without systemd-run there is no cap to check, and passing would say it was checked.
        assert!(!r.err.contains("systemd-run --user unavailable"), "this test needs systemd-run --user: {}", r.err);
        // Not there: systemd-run turned the value down and ffmpeg never started.
        let held = std::fs::read_to_string(&seen).unwrap_or_else(|e| panic!("{cap} did not reach ffmpeg ({e}):\n{}", r.err));
        let held: f64 = held.trim().parse().unwrap_or_else(|_| panic!("{cap}: the cap in force is {held:?}"));
        assert!((held - bytes).abs() <= bytes * 0.001, "{cap}: held to {held} bytes, expected {bytes}");
    }
}

/// Image subtitles as Blu-ray discs carry them, the contents of a `.sup` file: a dot on the
/// screen for a second from each of `cues` (in seconds). ffmpeg can copy these but cannot
/// make them, so they are written out here.
fn image_subtitles(cues: &[u32]) -> Vec<u8> {
    const PICTURE: [u8; 5] = [1, 64, 0, 180, 0x10];
    const WINDOW: [u8; 10] = [1, 0, 0, 10, 0, 10, 0, 2, 0, 1];
    let mut out = Vec::new();
    let mut segment = |secs: u32, kind: u8, data: &[u8]| {
        let time = (secs * 90_000).to_be_bytes();
        out.extend_from_slice(b"PG");
        out.extend_from_slice(&time);
        out.extend_from_slice(&time);
        out.push(kind);
        out.extend_from_slice(&(data.len() as u16).to_be_bytes());
        out.extend_from_slice(data);
    };
    for (n, &at) in cues.iter().enumerate() {
        let shown = (2 * n as u16).to_be_bytes();
        segment(at, 0x16, &[&PICTURE[..], &shown, &[0x80, 0, 0, 1, 0, 0, 0, 0, 0, 10, 0, 10]].concat());
        segment(at, 0x17, &WINDOW);
        segment(at, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
        segment(at, 0x15, &[0, 0, 0, 0xC0, 0, 0, 8, 0, 2, 0, 1, 1, 1, 0, 0]);
        segment(at, 0x80, &[]);
        let cleared = (2 * n as u16 + 1).to_be_bytes();
        segment(at + 1, 0x16, &[&PICTURE[..], &cleared, &[0, 0, 0, 0]].concat());
        segment(at + 1, 0x17, &WINDOW);
        segment(at + 1, 0x80, &[]);
    }
    out
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_long_track_that_is_not_kept_passes_the_length_check_and_a_cut_picture_does_not() {
    let c = Case::new("longtrack");
    // Six seconds of picture and sound, and a last subtitle a minute in: the container says
    // a minute, and MP4 takes no image subtitles.
    std::fs::write(c.videos().join("late.sup"), image_subtitles(&[1, 60])).unwrap();
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=24:d=6", "-f", "lavfi", "-i", "sine=f=440:d=6", "-i", "late.sup", "-map", "0", "-map", "1", "-map", "2", "-c:v", "libx264", "-preset",
        "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "-c:s", "copy", "long.mkv",
    ]);
    let src = c.videos().join("long.mkv");
    assert!(duration(&src) >= 59.0, "{}", duration(&src));

    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0");
    let out = c.out().join("long.mp4");
    is_av1_of(&out, &src);
    assert!((duration(&out) - 6.0).abs() < 0.2, "{}", duration(&out));
    let p = probe(&out);
    assert!(streams(&p, "subtitle").is_empty());
    assert_eq!(packets_md5(&out, "a:0"), packets_md5(&src, "a:0"));
    let notes = c.report("long")["notes"].to_string();
    assert!(notes.contains("subtitle 0 (hdmv_pgs_subtitle) dropped"), "{notes}");

    // The same file with an encode that stops halfway: what a long container forgives is
    // not the picture's own length.
    let halfway = c.stand_in_ffmpeg("if [[ \"${@: -1}\" == *partial.mp4 ]]; then exec \"$real\" \"${@:1:$#-1}\" -t 3 \"${@: -1}\"; fi");
    let other = c.dir.join("out-halfway");
    let r = c.encode_into(&other, &[&src], &["--ffmpeg", halfway.to_str().unwrap()]);
    assert_eq!(r.code, Some(3), "{}", r.err);
    r.has("encoded 0, skipped 0, failed 1").has("the finished video lasts 3.0 seconds where it should last 6.0");
    assert_eq!(c.outputs_in(&other), ["av1opt-log.tsv"]);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_report_set_aside_for_a_newer_encode_still_brings_the_original_back() {
    let c = Case::new("aside");
    let replace = |what: &Path, extra: &[&str]| {
        let mut a: Vec<std::ffi::OsString> = vec!["replace".into(), what.into(), "--anywhere".into()];
        a.extend(extra.iter().map(Into::into));
        c.av1opt(&a)
    };
    let read = |p: &Path| std::fs::read(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    let json = |p: &Path| serde_json::from_slice::<Value>(&read(p)).unwrap();
    let trash = c.dir.join("data/Trash/files");

    // An encode takes its original's place; the original is in the trash.
    let src = c.clip("x.mkv", "320x180", 4);
    let original = read(&src);
    c.encode(&[&src], &[]).ok().has("encoded 1,");
    let (out, report) = (c.out().join("x.mp4"), c.out().join("x.av1opt.json"));
    let first = read(&out);
    replace(&c.out(), &["--apply"]).ok();
    let placed = c.videos().join("x.mp4");
    assert!(read(&placed) == first && !src.exists() && !out.exists());
    assert!(read(&trash.join("x.mkv")) == original);

    // Another video of that name is encoded to the place the first came from.
    std::fs::create_dir(c.videos().join("later")).unwrap();
    let later = c.clip("later/x.mkv", "320x180", 5);
    c.encode(&[&later], &[]).ok().has("encoded 1,").has("was kept as");
    let (newer, newer_report) = (read(&out), read(&report));
    is_av1_of(&out, &later);
    made_from(&json(&report), &later);
    assert!(json(&report).get("replaced").is_none(), "{}", json(&report));

    // The first report is kept under a name that is still a report's.
    let found = entries(&c.out(), "x.replaced-");
    assert_eq!(found.len(), 1, "{found:?}");
    let aside = &found[0];
    let name = aside.file_name().unwrap().to_str().unwrap();
    let stem = name.strip_suffix(".av1opt.json").unwrap_or_else(|| panic!("{name}"));
    assert!(json(aside)["replaced"].is_object(), "{}", json(aside));
    made_from_gone(&json(aside), &src);
    replace(&c.out(), &["--undo"]).ok().has("1 original can go back to their place");

    // Undone from it: the original is back, the first encode beside its report, and the
    // newer encode and its report are as they were.
    replace(aside, &["--undo", "--apply"]).ok().has("1 original back in place");
    assert!(read(&src) == original, "the original came back changed");
    assert!(!placed.exists());
    assert!(read(&c.out().join(format!("{stem}.mp4"))) == first, "the first encode changed");
    assert!(read(&out) == newer && read(&report) == newer_report, "the newer encode was touched");
    assert!(entries(&trash, "").is_empty(), "{:?}", entries(&trash, ""));

    // The older encode no longer offers itself; the newer one still does, for its own source.
    assert_eq!(json(aside)["superseded"], true, "{}", json(aside));
    replace(aside, &["--apply"]).ok().has("a newer encode took the place of this one");
    assert!(read(&src) == original);
    replace(&report, &["--apply"]).ok().has("1 original replaced");
    assert!(read(&c.videos().join("later/x.mp4")) == newer && !later.exists());
    assert!(read(&src) == original, "the first original was touched");
}

/// A report's source by the path it had: that file has since gone to the trash.
fn made_from_gone(report: &Value, src: &Path) {
    let folder = std::fs::canonicalize(src.parent().unwrap()).unwrap();
    assert_eq!(report["input"].as_str().map(Path::new), Some(folder.join(src.file_name().unwrap()).as_path()), "{report}");
}

#[cfg(feature = "ui")]
mod queue {
    use super::*;
    use common::Server;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn head(s: &Server, id: u64) -> Value {
        let heads = s.get("/api/jobs/heads").json();
        heads["jobs"].as_array().unwrap().iter().find(|j| j["id"] == id).cloned().unwrap_or_else(|| panic!("job {id} is not in {heads}"))
    }

    fn status(s: &Server, id: u64) -> String {
        head(s, id)["status"].as_str().unwrap().to_string()
    }

    fn add(s: &Server, input: &Path, options: Value) -> u64 {
        let r = s.post("/api/jobs", &json!({ "inputs": [input], "roots": [], "out_dir": s.dir.join("out"), "options": options }));
        assert_eq!(r.status, 200, "{}", r.body);
        r.json()["id"].as_u64().unwrap()
    }

    #[test]
    #[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
    fn a_folder_queued_with_a_name_that_is_not_text_loses_only_that_file() {
        use std::os::unix::ffi::OsStrExt;
        let s = Server::start_with_tools("e2e-nottext", &ffmpeg_bin(), &ffprobe_bin(), |d| {
            small_clip(&d.join("videos/good.mp4"), &H264, 3600);
            std::fs::copy(d.join("videos/good.mp4"), d.join("videos").join(std::ffi::OsStr::from_bytes(b"w\xff.mp4"))).unwrap();
        });
        let id = add(&s, &s.dir.join("videos"), json!({ "preset": 12 }));
        let job = s.get(&format!("/api/jobs/{id}")).json();
        let files = job["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{job}");
        assert!(files[0]["input"].as_str().unwrap().ends_with("/good.mp4"), "{job}");
        assert_eq!(s.post(&format!("/api/jobs/{id}/cancel"), &json!({})).status, 200);
        assert_eq!(s.get("/api/state").status, 200);
    }

    #[test]
    #[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
    fn a_paused_queue_holds_its_encode_in_place_and_leaves_the_wait_out_of_the_timings() {
        let s = Server::start_with_tools("e2e-pause", &ffmpeg_bin(), &ffprobe_bin(), |d| scenes_clip(&d.join("videos"), "s.mp4"));
        let src = s.dir.join("videos/s.mp4");
        let began = Instant::now();
        let id = add(&s, &src, json!({ "preset": 6, "scenes": true }));
        wait_until("the encode to run ffmpeg", 60, || status(&s, id) == "running" && !ffmpegs_under(&s.dir).is_empty());

        // Paused: every ffmpeg of the job is stopped, not ended, and stays so.
        assert_eq!(s.post("/api/queue/pause", &json!({ "paused": true })).status, 200);
        wait_until("ffmpeg to be held", 10, || {
            let f = ffmpegs_under(&s.dir);
            !f.is_empty() && f.iter().all(|(_, state)| *state == 'T')
        });
        let held = ffmpegs_under(&s.dir);
        let heads = s.get("/api/jobs/heads").json();
        assert_eq!(heads["queue"]["hold"]["why"], "paused", "{heads}");
        assert_eq!(head(&s, id)["paused"], true);
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(ffmpegs_under(&s.dir), held, "a held ffmpeg ended or another started");
        assert_eq!(status(&s, id), "running");

        assert_eq!(s.post("/api/queue/pause", &json!({ "paused": false })).status, 200);
        wait_until("the encode to finish", 300, || status(&s, id) != "running");
        let wall = began.elapsed().as_secs_f64();
        let h = head(&s, id);
        assert_eq!((h["status"].as_str(), h["counts"]["ok"].as_u64(), h["error"].as_str()), (Some("done"), Some(1), None), "{h}");
        assert!(ffmpegs_under(&s.dir).is_empty());
        let out = s.dir.join("out/s.mp4");
        assert_eq!(frames(&out), 576);
        assert_in_step(&out, &src, "1");
        // The 2.5 s it was held are in neither timing.
        let r: Value = serde_json::from_slice(&std::fs::read(out.with_extension("av1opt.json")).unwrap()).unwrap();
        let worked = r["search_secs"].as_f64().unwrap() + r["encode_secs"].as_f64().unwrap();
        assert!(worked < wall - 2.0, "worked {worked:.1} s of {wall:.1} s on the clock");

        // The report is in History, and the output can take the original's place and give it back.
        let report = out.with_extension("av1opt.json");
        let state = |s: &Server| s.get("/api/history").json()["reports"][0]["replace"]["state"].as_str().unwrap_or("").to_string();
        assert_eq!(state(&s), "ready");
        let (original, encoded) = (std::fs::read(&src).unwrap(), std::fs::read(&out).unwrap());
        let r = s.post("/api/replace", &json!({ "report": report }));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(std::fs::read(&src).unwrap(), encoded);
        assert_eq!(std::fs::read(s.dir.join("data/Trash/files/s.mp4")).unwrap(), original);
        assert_eq!(state(&s), "replaced");
        let r = s.post("/api/replace/undo", &json!({ "report": report }));
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!((std::fs::read(&src).unwrap(), std::fs::read(&out).unwrap()), (original, encoded));
        assert_eq!(state(&s), "ready");
    }

    #[test]
    #[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
    fn cancelled_jobs_stop_at_once_come_back_when_asked_and_a_restart_goes_on() {
        let mut s = Server::start_with_tools("e2e-cancel", &ffmpeg_bin(), &ffprobe_bin(), |d| scenes_clip(&d.join("videos"), "s.mp4"));
        let src = s.dir.join("videos/s.mp4");
        let id = add(&s, &src, json!({ "preset": 6, "scenes": true }));
        wait_until("the encode to run ffmpeg", 60, || status(&s, id) == "running" && !ffmpegs_under(&s.dir).is_empty());
        assert_eq!(s.post(&format!("/api/jobs/{id}/cancel"), &json!({})).status, 200);
        wait_until("the job to stop", 20, || status(&s, id) == "cancelled");
        wait_until("ffmpeg to end", 5, || ffmpegs_under(&s.dir).is_empty());
        assert!(!s.dir.join("out/s.mp4").exists());

        // Cancelled while held: it ends all the same, and the pause stays on.
        let again = s.post(&format!("/api/jobs/{id}/again"), &json!({})).json()["id"].as_u64().unwrap();
        wait_until("the encode to run ffmpeg", 60, || status(&s, again) == "running" && !ffmpegs_under(&s.dir).is_empty());
        s.post("/api/queue/pause", &json!({ "paused": true }));
        wait_until("ffmpeg to be held", 10, || ffmpegs_under(&s.dir).iter().all(|(_, state)| *state == 'T') && !ffmpegs_under(&s.dir).is_empty());
        assert_eq!(s.post(&format!("/api/jobs/{again}/cancel"), &json!({})).status, 200);
        wait_until("the held job to stop", 20, || status(&s, again) == "cancelled");
        wait_until("ffmpeg to end", 5, || ffmpegs_under(&s.dir).is_empty());
        assert_eq!(s.get("/api/jobs/heads").json()["queue"]["paused"], true);

        // A paused queue starts nothing.
        let third = s.post(&format!("/api/jobs/{again}/again"), &json!({})).json()["id"].as_u64().unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(status(&s, third), "queued");
        assert!(ffmpegs_under(&s.dir).is_empty());
        s.post("/api/queue/pause", &json!({ "paused": false }));
        wait_until("chunks to be encoded", 180, || entries(&s.dir.join("out"), ".av1opt-work-").iter().any(|w| w.join("chunk00000.obu").exists()));

        // The server is stopped in the middle (the app is closed): ffmpeg ends with it, and
        // the next start takes the job up again, keeping the chunks that were done.
        assert!(s.terminate(), "server did not stop on SIGTERM");
        wait_until("ffmpeg to end with the server", 5, || ffmpegs_under(&s.dir).is_empty());
        let s2 = Server::start_in(&s.dir, &ffmpeg_bin(), &ffprobe_bin());
        let heads = s2.get("/api/jobs/heads").json();
        let id = heads["jobs"][0]["id"].as_u64().unwrap_or_else(|| panic!("no job after the restart: {heads}"));
        wait_until("the encode to finish", 300, || !matches!(status(&s2, id).as_str(), "queued" | "running"));
        let h = head(&s2, id);
        assert_eq!((h["status"].as_str(), h["counts"]["ok"].as_u64()), (Some("done"), Some(1)), "{h}");
        let out = s2.dir.join("out/s.mp4");
        assert_eq!(frames(&out), 576);
        assert_in_step(&out, &s2.dir.join("videos/s.mp4"), "1");
        assert!(entries(&s2.dir.join("out"), ".av1opt-").is_empty());
    }

    /// A short H.264 clip under `dir`, last written `age` seconds ago.
    fn small_clip(path: &Path, codec: &[&str], age: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let o = Command::new(ffmpeg_bin())
            .args(["-v", "error", "-nostdin", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=24:d=6"])
            .args(codec)
            .arg(path)
            .output()
            .expect("run ffmpeg");
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
    }

    const H264: [&str; 6] = ["-c:v", "libx264", "-preset", "ultrafast", "-crf", "16"];

    #[test]
    #[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
    fn a_watched_folder_queues_the_new_videos_worth_encoding_and_only_those() {
        let s = Server::start_with_tools("e2e-watch", &ffmpeg_bin(), &ffprobe_bin(), |d| small_clip(&d.join("videos/there.mp4"), &H264, 3600));
        let (dir, out) = (s.dir.join("videos"), s.dir.join("out"));
        let options = json!({ "preset": 10 });
        let r = s.post("/api/watch", &json!({ "path": dir, "out_dir": out, "options": options }));
        assert_eq!(r.status, 200, "{}", r.body);
        let id = r.json()["id"].as_u64().unwrap();
        let look = |s: &Server| {
            let r = s.post(&format!("/api/watch/{id}/look"), &json!({}));
            assert_eq!(r.status, 200, "{}", r.body);
            r.json()["watches"][0].clone()
        };
        let counts = |w: &Value| [&w["fresh"], &w["queued"], &w["left"], &w["before"]].map(|n| n.as_u64().unwrap());
        let jobs = |s: &Server| s.get("/api/jobs/heads").json()["jobs"].as_array().unwrap().clone();

        // The video that was there is not asked for, however often the folder is looked at.
        look(&s);
        let w = look(&s);
        assert_eq!((counts(&w), w["error"].as_str()), ([0, 0, 0, 1], None), "{w}");
        assert!(jobs(&s).is_empty());

        // Three turn up: one worth encoding, one in AV1 already, one still being written.
        small_clip(&dir.join("new/fresh.mp4"), &H264, 600);
        small_clip(&dir.join("new/done.mkv"), &["-c:v", "libsvtav1", "-preset", "12", "-crf", "40"], 600);
        small_clip(&dir.join("new/arriving.mp4"), &H264, 0);
        let w = look(&s);
        assert_eq!(counts(&w), [3, 0, 0, 1], "{w}");
        assert!(jobs(&s).is_empty(), "queued at first sight");
        let w = look(&s);
        assert_eq!((counts(&w), w["error"].as_str()), ([1, 1, 1, 1], None), "{w}");

        // One job, said to come from the watched folder, with the folder's settings.
        let all = jobs(&s);
        assert_eq!(all.len(), 1, "{all:?}");
        let job = all[0]["id"].as_u64().unwrap();
        let h = head(&s, job);
        assert_eq!(h["watch"].as_str(), std::fs::canonicalize(&dir).unwrap().to_str(), "{h}");
        assert_eq!(h["total"], 1, "{h}");
        wait_until("the encode to finish", 300, || !matches!(status(&s, job).as_str(), "queued" | "running"));
        let h = head(&s, job);
        assert_eq!((h["status"].as_str(), h["counts"]["ok"].as_u64(), h["error"].as_str()), (Some("done"), Some(1), None), "{h}");
        // The output keeps its place under the watched folder; originals are as they were.
        assert_eq!(frames(&out.join("new/fresh.mp4")), 144);
        let codec = |p: &Path| streams(&probe(p), "video")[0]["codec_name"].as_str().unwrap().to_string();
        assert_eq!((codec(&out.join("new/fresh.mp4")), codec(&dir.join("new/fresh.mp4"))), ("av1".into(), "h264".into()));
        assert!(!out.join("new/done.mkv").exists() && !out.join("there.mp4").exists());

        // A scan of the folder and the pick for a night: the two H.264 videos not yet in
        // AV1 that are long enough, best value first, and none when there is no time at all.
        let scan = s.post("/api/scans", &json!({ "paths": [dir] })).json()["id"].as_u64().unwrap();
        wait_until("the scan to end", 60, || s.get(&format!("/api/scans/{scan}")).json()["status"] == "done");
        let pick = |hours: f64| s.post(&format!("/api/scans/{scan}/pick"), &json!({ "hours": hours }));
        let p = pick(8.0).json();
        let names: Vec<&str> = p["paths"].as_array().unwrap().iter().map(|p| p.as_str().unwrap().rsplit('/').next().unwrap()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, ["arriving.mp4", "fresh.mp4", "there.mp4"], "{p}");
        assert!(p["secs"].as_f64().unwrap() > 0.0 && p["saved"].as_f64().unwrap() > 0.0, "{p}");
        assert_eq!(pick(1e-7).json()["paths"], json!([]));
        assert_eq!((pick(0.0).status, s.post("/api/scans/999/pick", &json!({ "hours": 8 })).status), (400, 404));

        // Looked at again, nothing is queued twice; the one being written is still waited for.
        // It is written to again first: the encode and the scan can take longer than a file
        // has to stay untouched to count as finished.
        let f = std::fs::File::options().write(true).open(dir.join("new/arriving.mp4")).unwrap();
        f.set_modified(std::time::SystemTime::now()).unwrap();
        let w = look(&s);
        assert_eq!(counts(&w), [1, 1, 1, 1], "{w}");
        assert_eq!(jobs(&s).len(), 1);
        // The folder a job was queued from by hand is not replaced by the watched folder's.
        let saved: Value = serde_json::from_slice(&std::fs::read(s.data("ui.json")).unwrap()).unwrap();
        assert!(saved["out_dir"].is_null(), "{saved}");
    }
}

/// Slide shows and time lapses: a clip of a second or two holds a frame or two, and scoring
/// every third frame then leaves clips without a score.
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn videos_of_a_few_frames_a_second_are_measured_on_clips_that_hold_enough_of_them() {
    let c = Case::new("low-rate");
    let long = [("one-fps.mp4", "1", "40"), ("two-fps.mp4", "2", "30"), ("half-fps.mp4", "1/2", "60")];
    // Too short for more than one clip, which is then all there is to encode.
    let short = [("five-slides.mp4", "1", "5"), ("two-fps-short.mp4", "2", "4")];
    for (name, rate, secs) in long.iter().chain(&short) {
        let picture = format!("testsrc2=s=320x180:r={rate}:d={secs}");
        c.ffmpeg(&["-f", "lavfi", "-i", &picture, "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", name]);
    }
    // The commands are printed: they show how the clips were encoded.
    let encode = |sources: &[(&str, &str, &str)]| {
        let inputs: Vec<PathBuf> = sources.iter().map(|(name, _, _)| c.videos().join(name)).collect();
        let o = c.command().env("AV1OPT_DEBUG", "1").args(["encode", "--preset", "10", "--force", "-o"]).arg(c.out()).args(&inputs).output().unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(!log.contains("panicked"), "{log}");
        assert_eq!(o.status.code(), Some(0), "{log}");
        assert!(log.contains(&format!("encoded {}, skipped 0, failed 0", sources.len())), "{log}");
        for (name, _, _) in sources {
            let (src, out) = (c.videos().join(name), c.out().join(name));
            assert_eq!(frames(&out), frames(&src), "{name}");
            assert!((duration(&out) - duration(&src)).abs() < 2.1, "{name}: {} against {}", duration(&out), duration(&src));
        }
        log
    };
    let log = encode(&long);
    // Encoded end to end, not clip by clip.
    assert!(log.contains("samples.txt"), "{log}");
    assert!(!log.contains("sample0.crf"), "{log}");
    encode(&short);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn wide_pixels_keep_their_shape_when_stretches_are_encoded_again() {
    let c = Case::new("shape-repair");
    c.scenes_clip("uneven.mp4");
    // 640x360 of 16:15 pixels, shown 256:135, as a DVD or an anamorphic camera makes them. The
    // stretches encoded again are joined from a bare stream, which has no shape of its own.
    c.ffmpeg(&["-i", "uneven.mp4", "-vf", "setsar=16/15", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "copy", "wide.mkv"]);
    let src = c.videos().join("wide.mkv");
    for container in ["mp4", "mkv"] {
        let out_dir = c.dir.join(format!("out-{container}"));
        c.encode_into(&out_dir, &[&src], &["--container", container]).ok().has("encoding again:");
        let v = video(&out_dir.join(format!("wide.{container}")));
        // ffmpeg's -aspect takes terms up to 255, so 256:135 comes back as 201:106.
        let ratio = |key: &str| v[key].as_str().and_then(|r| r.split_once(':')).map(|(n, d)| n.parse::<f64>().unwrap() / d.parse::<f64>().unwrap());
        let (pixel, shown) = (ratio("sample_aspect_ratio").unwrap_or(1.0), ratio("display_aspect_ratio").unwrap_or(0.0));
        assert!((pixel / (16.0 / 15.0) - 1.0).abs() < 0.001 && (shown / (256.0 / 135.0) - 1.0).abs() < 0.001, "{container}: {v}");
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn sound_keeps_its_place_against_the_picture_when_stretches_are_encoded_again() {
    let c = Case::new("sync-repair");
    c.scenes_clip("uneven.mp4");
    // Transport streams, as television is recorded: one whose sound starts 0.3 s after its
    // picture, one whose picture starts 0.3 s after its sound. Joined again after repair, the
    // first lost the 0.3 s and the second could not be measured at all.
    c.ffmpeg(&["-i", "uneven.mp4", "-itsoffset", "0.3", "-i", "uneven.mp4", "-map", "0:v", "-map", "1:a", "-c", "copy", "late-sound.ts"]);
    c.ffmpeg(&["-itsoffset", "0.3", "-i", "uneven.mp4", "-i", "uneven.mp4", "-map", "0:v", "-map", "1:a", "-c", "copy", "late-picture.ts"]);
    for name in ["late-sound.ts", "late-picture.ts"] {
        let src = c.videos().join(name);
        for container in ["mp4", "mkv"] {
            let out_dir = c.dir.join(format!("out-{container}"));
            c.encode_into(&out_dir, &[&src], &["--container", container]).ok().has("encoding again:");
            let out = out_dir.join(name).with_extension(container);
            let (before, after) = (sound_lead(&src), sound_lead(&out));
            assert!((before - after).abs() < 1.0 / 24.0, "{name} to {container}: sound led by {before:.3} s, now {after:.3} s");
            assert_eq!(frames(&out), 576, "{name} to {container}");
            assert_in_step(&out, &src, "1");
        }
    }
}

/// A stand-in ffmpeg that rewrites what libvmaf logged for two scored frames of the whole-video
/// check (frames 300 and 303), and with `always` for two of every stretch scored after that:
/// what a check reads when a decoder hands it wrecked pictures.
fn wrecking_two_scored_frames(c: &Case, always: bool) -> PathBuf {
    // (The log is named in the filter graph, and written where ffmpeg is run.)
    let wreck = |log: &str, first: u32| {
        format!(
            "*log_path={log}*) \"$real\" \"$@\" || exit $?; f=$(printf %s \"$*\" | sed 's/.*log_path=\\([^: ]*\\).*/\\1/'); awk '/\"frameNum\"/ {{ n = $2 + 0 }} /\"vmaf\":/ && n >= {first} && n < {} {{ sub(/[0-9.]+$/, \"55.5\") }} {{ print }}' \"$f\" > wrecked.json && mv wrecked.json \"$f\"; exit 0;;",
            first + 6
        )
    };
    let stretches = if always { wreck("vmaf-frames-*.json", 60) } else { String::new() };
    c.stand_in_ffmpeg(&format!("case \"$*\" in\n{}\n{stretches}\nesac", wreck("survey-vmaf.json", 300)))
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn frames_scored_far_below_the_frames_around_them_have_their_stretch_encoded_again() {
    let c = Case::new("far-below");
    let src = c.clip("g.mp4", "320x180", 25);
    let far = |r: &Value| r["whole"]["far_below"].as_array().cloned().unwrap_or_default();
    let for_frames = |r: &Value| r["whole"]["stretches"].as_array().unwrap().iter().filter(|s| s["for_frames"] == true).cloned().collect::<Vec<_>>();

    // As it comes: no such frame, and nothing said of any.
    let plain = c.dir.join("out-plain");
    c.encode_into(&plain, &[&src], &[]).ok().lacks("far below");
    let r = c.report_in(&plain, "g");
    assert!(far(&r).is_empty() && for_frames(&r).is_empty(), "{r}");

    // Two scored frames read as wrecked, once: their windows hold the floor all the same (two
    // of forty at 55 take under two points off), so only the frames give them away. The GOP they
    // are in is encoded again at the CRF it had, comes back whole, and goes in.
    let once = c.dir.join("out-once");
    let ffmpeg = wrecking_two_scored_frames(&c, false);
    let run = c.encode_into(&once, &[&src], &["--ffmpeg", ffmpeg.to_str().unwrap()]);
    run.ok().has("2 frames at 0:00:12 scored far below the frames around them (VMAF 55.5 at the lowest among frames at ").has("which is not how a hard scene looks: that stretch is encoded again");
    run.has(", no frame far below those around it (CRF ").has("which is not how a hard scene looks: that stretch was encoded again");
    let r = c.report_in(&once, "g");
    let found = far(&r);
    assert_eq!(found.len(), 1, "{r}");
    assert_eq!((found[0]["frames"].as_u64(), found[0]["still"].as_u64(), found[0]["vmaf"].as_f64()), (Some(2), Some(0), Some(55.5)), "{r}");
    let again = for_frames(&r);
    assert_eq!(again.len(), 1, "{r}");
    assert_eq!(again[0]["crf"], r["crf"], "{r}");
    assert!((again[0]["start_secs"].as_f64().unwrap() - 241.0 / 24.0).abs() < 0.01 && again[0]["frames"] == 241, "{r}");
    let out = once.join("g.mp4");
    assert_eq!(frames(&out), frames(&src));
    assert_in_step(&out, &src, "1");
    assert_eq!(key_frames(&out), key_frames(&plain.join("g.mp4")));

    // Read as wrecked every time, at any CRF: that is how the picture scores there. Encoded as
    // it was and five steps lower, and then kept as it was; the video is not failed for it.
    let always = c.dir.join("out-always");
    let ffmpeg = wrecking_two_scored_frames(&c, true);
    let run = c.encode_into(&always, &[&src], &["--ffmpeg", ffmpeg.to_str().unwrap()]);
    run.ok().has("2 frames at 0:00:12 scored far below the frames around them").has(", 2 frames far below those around them (CRF ");
    run.has("that stretch was encoded again, and 2 frames still score so: kept as the picture is there");
    let r = c.report_in(&always, "g");
    assert_eq!(far(&r)[0]["still"].as_u64(), Some(2), "{r}");
    assert!(for_frames(&r).is_empty(), "{r}");
    assert_eq!(run.err.matches(" frames far below those around them (CRF ").count(), 2, "{}", run.err);
    assert_eq!(frames(&always.join("g.mp4")), frames(&src));
}

/// Where each GOP of the first video stream starts, by frame number.
fn key_frames(path: &Path) -> Vec<usize> {
    let out = ffprobe(&["-select_streams", "v:0", "-show_entries", "packet=flags", "-of", "csv=p=0"], path);
    out.lines().filter(|l| !l.trim().is_empty()).enumerate().filter(|(_, l)| l.contains('K')).map(|(i, _)| i).collect()
}

/// The values a field takes in the sequence headers of an AV1 stream, each time one is
/// written (in the container's own header too), as ffmpeg's `trace_headers` reads them.
fn sequence_header_field(path: &Path, field: &str) -> Vec<u64> {
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "trace", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-c", "copy", "-bsf:v", "trace_headers", "-f", "null", "-"])
        .output()
        .expect("run ffmpeg");
    let err = String::from_utf8_lossy(&o.stderr);
    err.lines()
        .filter(|l| l.contains("trace_headers") && l.split_whitespace().nth(4) == Some(field))
        .filter_map(|l| l.rsplit("= ").next()?.trim().parse().ok())
        .collect()
}

/// Mean luma of every frame of the first video stream, on a 10-bit scale whatever its own.
fn luma_means(path: &Path) -> Vec<f64> {
    let o = Command::new(ffmpeg_bin())
        .args(["-v", "error", "-nostdin", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-vf", "format=yuv420p10le,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-f", "null", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.split("YAVG=").nth(1)?.trim().parse().ok()).collect()
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_full_range_video_stays_full_range_where_stretches_are_encoded_again() {
    let c = Case::new("range-repair");
    c.scenes_clip("hard.mp4");
    // Full range, as phones and screen recorders write it, with an easy 12 s at the end that
    // the whole-video check leaves as the one pass made it. The stretches encoded again were
    // cut from the source in limited range: their sequence headers said so, the rest's said
    // full, and their brightness moved by up to 16 steps of 1023 against the source while the
    // one pass's moved by 0.1.
    c.ffmpeg(&[
        "-i", "hard.mp4", "-f", "lavfi", "-i", "testsrc=s=640x360:r=24:d=12", "-f", "lavfi", "-i", "sine=f=440:d=12",
        "-filter_complex", "[0:v][0:a][1:v][2:a]concat=n=2:v=1:a=1[v][a];[v]scale=out_range=pc[w]", "-map", "[w]", "-map", "[a]",
        "-color_range", "pc", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", "full.mp4",
    ]);
    let src = c.videos().join("full.mp4");
    assert_eq!(video(&src)["color_range"], "pc");
    // The stretches went in: a piece in the other range would be refused (see
    // `sequence_header::joinable`), and every header would still say full.
    c.encode(&[&src], &[]).ok().has("encoding again:").has("encoded again at CRF").lacks("could not be encoded again");
    assert_one_range(&c.out().join("full.mp4"), &src, true);
}

/// Every GOP of `out` says the range `full` in its own sequence header, the container agrees,
/// and its brightness against `src` is the same GOP by GOP: what is encoded again sits where
/// the one pass does. Two steps of 1023 are half a step of 8-bit video; encoding alone moved
/// the darkest scene by 1.4.
fn assert_one_range(out: &Path, src: &Path, full: bool) {
    let keys = key_frames(out);
    assert!(keys.len() >= 3, "{keys:?}");
    let ranges = sequence_header_field(out, "color_range");
    assert!(ranges.len() >= keys.len() && ranges.iter().all(|r| *r == u64::from(full)), "{ranges:?} for GOPs at {keys:?}");
    assert_eq!(video(out)["color_range"], if full { "pc" } else { "tv" });
    let (got, want) = (luma_means(out), luma_means(src));
    assert_eq!(got.len(), want.len());
    let bounds: Vec<usize> = keys.iter().copied().chain([got.len()]).collect();
    let offsets: Vec<f64> = bounds.windows(2).map(|w| (w[0]..w[1]).map(|i| got[i] - want[i]).sum::<f64>() / (w[1] - w[0]) as f64).collect();
    assert!(offsets.windows(2).all(|o| (o[1] - o[0]).abs() < 2.0), "luma against the source, GOP by GOP from {keys:?}: {offsets:.2?}");
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_range_the_container_names_against_the_video_itself_gives_way_to_the_video() {
    let c = Case::new("range-conflict");
    c.scenes_clip("hard.mp4");
    // The clip of the test above in full range and in limited range, each copied into
    // Matroska with the other range named on the stream. Named colours make x264 write the
    // range into the stream itself (without them it writes none, and the container's word is
    // the only one). ffmpeg's decoder, the one pass and a browser go by what the H.264 stream
    // says; the cuts went by the container, so
    // every stretch encoded again said the other range and was refused, and the weak
    // stretches stayed (lowest 5 s 86.5 against a floor of 89).
    for (range, flag) in [("pc", "scale=out_range=pc"), ("tv", "null")] {
        c.ffmpeg(&[
            "-i", "hard.mp4", "-f", "lavfi", "-i", "testsrc=s=640x360:r=24:d=12", "-f", "lavfi", "-i", "sine=f=440:d=12",
            "-filter_complex", &format!("[0:v][0:a][1:v][2:a]concat=n=2:v=1:a=1[v][a];[v]{flag}[w]"), "-map", "[w]", "-map", "[a]",
            "-color_range", range, "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "64k", &format!("{range}.mp4"),
        ]);
    }
    c.ffmpeg(&["-i", "pc.mp4", "-c", "copy", "-color_range", "tv", "full-says-limited.mkv"]);
    c.ffmpeg(&["-i", "tv.mp4", "-c", "copy", "-color_range", "pc", "limited-says-full.mkv"]);
    for (name, full) in [("full-says-limited", true), ("limited-says-full", false)] {
        let src = c.videos().join(format!("{name}.mkv"));
        assert_eq!(video(&src)["color_range"], if full { "tv" } else { "pc" }, "{name}");
        let decoded = ffprobe(&["-select_streams", "v:0", "-read_intervals", "%+#1", "-show_entries", "frame=color_range", "-of", "csv=p=0"], &src);
        assert_eq!(decoded.trim().trim_end_matches(','), if full { "pc" } else { "tv" }, "{name}");
        c.encode(&[&src], &[]).ok().has("encoding again:").has("encoded again at CRF").lacks("could not be encoded again");
        assert_one_range(&c.out().join(format!("{name}.mp4")), &src, full);
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_video_whose_frames_come_slower_than_it_says_has_key_frames_ten_seconds_apart() {
    let c = Case::new("uneven-keys");
    // The scenes of `scenes_clip` and an easy 12 s, drawn at 48 fps and thinned to 24 on
    // average as a phone's camera thins them: mostly every other frame, one in seven a frame
    // early, so the file says 48 fps. Told 10 s at the declared rate, the encoder put its key
    // frames 20 s apart, and the stretch found weak took the whole 36 s to encode again.
    // Written to MP4 and to Matroska, which states one frame's length and has ffmpeg read 48
    // fps as both rates: only its packets say 24.
    for name in ["uneven.mp4", "uneven-mkv.mkv"] {
        c.ffmpeg(&[
            "-f", "lavfi", "-i", "testsrc2=s=640x360:r=48:d=5", "-f", "lavfi", "-i", "mandelbrot=s=640x360:r=48,trim=duration=7",
            "-f", "lavfi", "-i", "sierpinski=s=640x360:r=48:seed=1,trim=duration=7",
            "-f", "lavfi", "-i", "life=s=640x360:r=48:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=5",
            "-f", "lavfi", "-i", "testsrc=s=640x360:r=48:d=12", "-f", "lavfi", "-i", "sine=f=440:d=36",
            "-filter_complex",
            "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[3:v]format=yuv420p[d];[4:v]format=yuv420p[e];\
             [a][b][c][d][e]concat=n=5:v=1:a=0,select='not(mod(n\\,2))*not(eq(mod(n\\,14)\\,6))+eq(mod(n\\,14)\\,5)'[v]",
            "-map", "[v]", "-map", "5:a", "-fps_mode", "passthrough", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16",
            "-c:a", "aac", "-b:a", "64k", "-bitexact", "-fflags", "+bitexact", name,
        ]);
    }
    for (name, average) in [("uneven.mp4", "865/36"), ("uneven-mkv.mkv", "48/1")] {
        let src = c.videos().join(name);
        let v = video(&src);
        assert_eq!((v["r_frame_rate"].as_str(), v["avg_frame_rate"].as_str()), (Some("48/1"), Some(average)), "{v}");
        let run = c.encode(&[&src], &[]);
        run.ok().has("encoding again:");
        // The one pass and every stretch encoded again have their key frames 10 s apart.
        let out = c.out().join(Path::new(name).with_extension("mp4"));
        assert_ten_seconds_apart(&out);
        // So what is encoded again is a whole number of those 10 s, and less than all of it.
        let again = run.err.lines().find_map(|l| l.strip_prefix("encoding again: ")).unwrap();
        let clock = again.split_once('(').and_then(|(_, r)| r.split_once(')')).map(|(t, _)| t).unwrap();
        let secs = clock.split(':').fold(0, |sum, part| sum * 60 + part.parse::<u32>().unwrap());
        assert!(secs % 10 == 0 && secs < 36, "{name}: {again}");
    }
}

/// Key frames at 0, 10, 20 and 30 s of a 36 s video.
fn assert_ten_seconds_apart(out: &Path) {
    let times = frame_times(out);
    let keys: Vec<f64> = key_frames(out).iter().map(|&k| times[k]).collect();
    assert_eq!(keys.len(), 4, "{}: {keys:?}", out.display());
    assert!(keys.iter().enumerate().all(|(i, t)| (t - 10.0 * i as f64).abs() < 0.05), "{}: key frames at {keys:?}", out.display());
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn a_matroska_video_declared_at_30_fps_with_a_frame_every_half_second_is_checked_at_its_own_rate() {
    let c = Case::new("slow-matroska");
    // The scenes of `scenes_clip` and an easy 12 s at 30 fps, a frame kept every half second,
    // written to Matroska as they come: it says 30 fps for both rates. Cut on a grid of 30
    // for the check of the joined video, each frame was there 15 times; VMAF reads frames
    // that do not move lower, and the stretch encoded again read 96.09 there against 100.00
    // by itself, which failed the file as broken inside av1opt.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=640x360:r=30:d=5", "-f", "lavfi", "-i", "mandelbrot=s=640x360:r=30,trim=duration=7",
        "-f", "lavfi", "-i", "sierpinski=s=640x360:r=30:seed=1,trim=duration=7",
        "-f", "lavfi", "-i", "life=s=640x360:r=30:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=5",
        "-f", "lavfi", "-i", "testsrc=s=640x360:r=30:d=12",
        "-filter_complex",
        "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[3:v]format=yuv420p[d];[4:v]format=yuv420p[e];\
         [a][b][c][d][e]concat=n=5:v=1:a=0,select='not(mod(n\\,15))'[v]",
        "-map", "[v]", "-fps_mode", "passthrough", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16",
        "-bitexact", "-fflags", "+bitexact", "slow.mkv",
    ]);
    let src = c.videos().join("slow.mkv");
    let v = video(&src);
    assert_eq!((v["r_frame_rate"].as_str(), v["avg_frame_rate"].as_str()), (Some("30/1"), Some("30/1")), "{v}");
    let run = c.encode(&[&src], &[]);
    run.ok().has("2.00 fps").has("joined video at");
    assert_ten_seconds_apart(&c.out().join("slow.mp4"));
}

/// What a player shows as a track's name: Matroska's title, MP4's name as ffmpeg reads it.
fn track_name(stream: &Value) -> Option<&str> {
    tag(stream, "title").or_else(|| tag(stream, "name"))
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn track_names_languages_and_marks_are_read_back_on_both_routes() {
    let c = Case::new("track-names");
    c.scenes_clip("uneven.mp4");
    std::fs::write(c.videos().join("signs.srt"), "1\n00:00:01,000 --> 00:00:02,500\nA sign\n").unwrap();
    // MP4 keeps a track's name in its user data, which ffmpeg reads as `name` and writes from
    // `title`: copied as tags, MP4 to MP4 lost every name.
    c.ffmpeg(&[
        "-i", "uneven.mp4", "-i", "signs.srt", "-map", "0", "-map", "1", "-c", "copy", "-c:s", "mov_text",
        "-metadata:s:v:0", "title=Main picture", "-metadata:s:v:0", "language=deu", "-metadata:s:a:0", "title=Commentary",
        "-metadata:s:a:0", "language=fra", "-metadata:s:s:0", "title=Signs", "-metadata:s:s:0", "language=eng", "named.mp4",
    ]);
    let src = c.videos().join("named.mp4");
    let p = probe(&src);
    assert_eq!(track_name(streams(&p, "audio")[0]), Some("Commentary"), "{p}");
    // Into MP4 and Matroska, after stretches were encoded again and the video joined from a
    // bare stream, which has no name, language or mark of its own.
    for container in ["mp4", "mkv"] {
        let out_dir = c.dir.join(format!("out-{container}"));
        c.encode_into(&out_dir, &[&src], &["--container", container]).ok().has("encoding again:");
        let p = probe(&out_dir.join(format!("named.{container}")));
        let (v, a, s) = (streams(&p, "video")[0], streams(&p, "audio")[0], streams(&p, "subtitle")[0]);
        for (stream, name, language) in [(v, "Main picture", "deu"), (a, "Commentary", "fra"), (s, "Signs", "eng")] {
            assert_eq!((track_name(stream), tag(stream, "language")), (Some(name), Some(language)), "{container}: {stream}");
        }
        assert_eq!(v["disposition"]["default"], 1, "{container}: {v}");
        if container == "mkv" {
            // Under its title, where players look, and not in a tag NAME as well.
            assert!(tag(a, "title").is_some() && a["tags"].get("NAME").is_none(), "{a}");
        }
    }
    // The one pass and the cut name them too, on a picture easy enough to need no repair.
    c.clip("easy.mp4", "320x180", 8);
    c.ffmpeg(&[
        "-i", "easy.mp4", "-c", "copy", "-metadata:s:v:0", "title=Main picture", "-metadata:s:v:0", "language=deu", "-metadata:s:a:0", "title=Commentary",
        "-metadata:s:a:0", "language=fra", "easy-named.mp4",
    ]);
    let src = c.videos().join("easy-named.mp4");
    for (folder, extra) in [("plain", None), ("cut", Some("6-end"))] {
        let out_dir = c.dir.join(folder);
        let mut args = vec!["--container", "mkv"];
        if let Some(range) = extra {
            args.extend(["--remove", range]);
        }
        c.encode_into(&out_dir, &[&src], &args).ok();
        let p = probe(&out_dir.join("easy-named.mkv"));
        let (v, a) = (streams(&p, "video")[0], streams(&p, "audio")[0]);
        for (stream, name, language) in [(v, "Main picture", "deu"), (a, "Commentary", "fra")] {
            assert_eq!((track_name(stream), tag(stream, "language")), (Some(name), Some(language)), "{folder}: {stream}");
        }
    }
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn chapters_stay_in_place_after_a_cut_wherever_the_file_starts() {
    let c = Case::new("cut-chapters");
    c.clip("plain.mp4", "320x180", 10);
    // Chapters at 0-4, 4-7 and 7-10 s from the picture's start, written in the file's own
    // times, which for the second file start at 1.4 s (-output_ts_offset leaves chapters
    // where they are, so they are moved by hand).
    for (name, start) in [("zero.mkv", "0"), ("late.mkv", "1.4")] {
        let at = |secs: u32| secs * 1000 + if start == "0" { 0 } else { 1400 };
        let meta = format!(
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle=Two\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle=Three\n",
            at(0), at(4), at(4), at(7), at(7), at(10)
        );
        std::fs::write(c.videos().join("meta.txt"), meta).unwrap();
        c.ffmpeg(&["-i", "plain.mp4", "-f", "ffmetadata", "-i", "meta.txt", "-map", "0", "-map_chapters", "1", "-c", "copy", "-output_ts_offset", start, name]);
        let src = c.videos().join(name);
        let begins = probe(&src)["format"]["start_time"].as_str().and_then(|t| t.parse::<f64>().ok()).unwrap();
        assert!((begins - start.parse::<f64>().unwrap()).abs() < 0.01, "{name} starts at {begins}");
        let out_dir = c.dir.join(name.trim_end_matches(".mkv"));
        c.encode_into(&out_dir, &[&src], &["--container", "mkv", "--remove", "2-4"]).ok();
        let p = probe(&out_dir.join(name));
        // The picture out of the cut is still the default track, as it was in the source.
        assert_eq!(streams(&p, "video")[0]["disposition"]["default"], 1, "{name}: {p}");
        let got: Vec<(f64, f64, String)> = p["chapters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ch| (ch["start_time"].as_str().unwrap().parse().unwrap(), ch["end_time"].as_str().unwrap().parse().unwrap(), tag(ch, "title").unwrap_or("").to_string()))
            .collect();
        let want = [(0.0, 2.0, "One"), (2.0, 5.0, "Two"), (5.0, 8.0, "Three")];
        assert_eq!(got.len(), want.len(), "{name}: {got:?}");
        for ((s, e, t), (ws, we, wt)) in got.iter().zip(want) {
            assert!((s - ws).abs() < 0.05 && (e - we).abs() < 0.05 && t == wt, "{name}: {got:?}");
        }
    }
}

/// An encode of a short clip into `out` with the run killed at `step` (see `AV1OPT_STOP_AT`),
/// as a power cut would end it there: nothing is cleaned up.
#[cfg(feature = "stop-points")]
fn encode_killed_at(name: &str, step: &str) -> (Case, PathBuf) {
    use std::os::unix::process::ExitStatusExt;
    let c = Case::new(name);
    let src = c.clip("a.mp4", "320x180", 3);
    let mut args: Vec<std::ffi::OsString> = vec!["encode".into(), "-o".into(), c.out().into()];
    args.extend(FAST.iter().map(Into::into));
    args.push(src.clone().into());
    let o = c.command().env("AV1OPT_STOP_AT", step).args(&args).output().unwrap();
    assert_eq!(o.status.signal(), Some(libc::SIGKILL), "not killed at {step}:\n{}", String::from_utf8_lossy(&o.stderr));
    (c, src)
}

/// The lines of av1opt's own record and of the encode history.
#[cfg(feature = "stop-points")]
fn record_lines(c: &Case) -> (usize, usize) {
    let lines = |name: &str| std::fs::read_to_string(c.dir.join("data/av1opt").join(name)).map_or(0, |t| t.lines().count());
    (lines("ledger.jsonl"), lines("history.jsonl"))
}

/// What the run left in the output folder that is its own and hidden.
#[cfg(feature = "stop-points")]
fn left_hidden(c: &Case) -> Vec<String> {
    c.outputs().into_iter().filter(|n| n.starts_with(".av1opt-tmp-") || n.starts_with(".av1opt-work-")).collect()
}

/// Replacing the original with the output, which needs a whole output and its report.
#[cfg(feature = "stop-points")]
fn replaces(c: &Case) {
    let output = std::fs::read(c.out().join("a.mp4")).unwrap();
    let r = c.av1opt(&[OsStr::new("replace"), c.out().as_os_str(), c.videos().as_os_str(), OsStr::new("--apply")]);
    r.ok().has("1 original replaced");
    assert!(std::fs::read(c.videos().join("a.mp4")).unwrap() == output && !c.out().join("a.mp4").exists());
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_before_its_output_left_the_temporary_folder_is_encoded_again() {
    let (c, src) = encode_killed_at("killed-ready", "encode:ready");
    assert!(!c.out().join("a.mp4").exists() && !c.out().join("a.av1opt.json").exists());
    assert_eq!(record_lines(&c), (0, 0));
    assert_eq!(left_hidden(&c).len(), 1, "{:?}", c.outputs());
    c.encode(&[&src], &[]).ok().has("encoded 1, skipped 0, failed 0, already done 0");
    assert!(left_hidden(&c).is_empty(), "{:?}", c.outputs());
    assert_eq!(record_lines(&c), (1, 1));
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_with_its_output_in_place_and_no_report_is_not_taken_for_done() {
    let (c, src) = encode_killed_at("killed-moved", "encode:moved");
    let output = std::fs::read(c.out().join("a.mp4")).unwrap();
    assert!(!c.out().join("a.av1opt.json").exists());
    // Nothing tells it from a file somebody put there: it is left as it is, and said to be.
    c.encode(&[&src], &[]).has("not verified, left alone (it has no report)").has("already done 0");
    assert_eq!(std::fs::read(c.out().join("a.mp4")).unwrap(), output);
    assert!(!c.out().join("a.av1opt.json").exists());
    assert_eq!(record_lines(&c), (0, 0));
    c.av1opt(&[OsStr::new("replace"), c.out().as_os_str(), c.videos().as_os_str(), OsStr::new("--apply")]).has("no av1opt reports");
    assert!(src.exists());
    std::fs::remove_file(c.out().join("a.mp4")).unwrap();
    c.encode(&[&src], &[]).ok().has("encoded 1,");
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_once_its_report_was_written_is_done_and_can_replace_its_original() {
    let (c, src) = encode_killed_at("killed-reported", "encode:reported");
    assert!(c.out().join("a.mp4").exists() && c.out().join("a.av1opt.json").exists());
    assert_eq!(record_lines(&c), (0, 0));
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    // Not on av1opt's record, so the page leaves it; named here, the report is vouched for.
    c.av1opt(&[OsStr::new("adopt"), c.out().as_os_str(), c.videos().as_os_str(), OsStr::new("--apply")]).ok().has("1 output taken on record");
    assert_eq!(record_lines(&c), (1, 0));
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_once_on_record_is_done_and_can_replace_its_original() {
    let (c, src) = encode_killed_at("killed-recorded", "encode:recorded");
    assert_eq!(record_lines(&c), (1, 0));
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_once_in_the_history_is_done_and_can_replace_its_original() {
    let (c, src) = encode_killed_at("killed-history", "encode:history");
    assert_eq!(record_lines(&c), (1, 1));
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    assert_eq!(record_lines(&c), (1, 1));
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_before_its_line_in_the_log_is_done_and_leaves_only_an_empty_folder() {
    let (c, src) = encode_killed_at("killed-finished", "encode:finished");
    let log = std::fs::read_to_string(c.out().join("av1opt-log.tsv")).unwrap_or_default();
    assert!(!log.contains("\tok\t"), "{log}");
    // The temporary folder holds nothing by then; it goes with the next encode into this folder.
    let left = left_hidden(&c);
    assert_eq!(left.len(), 1, "{:?}", c.outputs());
    assert_eq!(std::fs::read_dir(c.out().join(&left[0])).unwrap().count(), 0);
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    replaces(&c);
}

#[cfg(feature = "stop-points")]
#[test]
#[ignore = "needs ffmpeg with libsvtav1 and libvmaf"]
fn an_encode_killed_once_its_line_was_in_the_log_is_done_and_can_replace_its_original() {
    let (c, src) = encode_killed_at("killed-logged", "batch:logged");
    assert!(std::fs::read_to_string(c.out().join("av1opt-log.tsv")).unwrap().contains("\tok\t"));
    assert!(left_hidden(&c).is_empty(), "{:?}", c.outputs());
    c.encode(&[&src], &[]).ok().has("encoded 0, skipped 0, failed 0, already done 1");
    replaces(&c);
}

#[test]
#[ignore = "needs ffmpeg with libsvtav1, libaom and libvmaf"]
fn a_libaom_encode_is_searched_checked_whole_and_repaired_in_whole_crf_steps() {
    let c = Case::new("aom");
    // 24 s at 12 fps, 320x180 (libaom is slow): easy but for 12 s to 16 s, in the second of
    // three ten-second GOPs.
    c.ffmpeg(&[
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=12:d=12", "-f", "lavfi", "-i", "life=s=320x180:r=12:mold=10:ratio=0.1:seed=1:death_color=#C83232:life_color=#00ff00,trim=duration=4",
        "-f", "lavfi", "-i", "testsrc2=s=320x180:r=12:d=8", "-f", "lavfi", "-i", "sine=f=440:d=24",
        "-filter_complex", "[0:v]format=yuv420p[a];[1:v]format=yuv420p[b];[2:v]format=yuv420p[c];[a][b][c]concat=n=3:v=1:a=0[v]",
        "-map", "[v]", "-map", "3:a", "-c:v", "libx264", "-preset", "ultrafast", "-crf", "16", "-c:a", "aac", "-b:a", "64k", "weak.mp4",
    ]);
    let src = c.videos().join("weak.mp4");
    let r = c.av1opt(&["encode", "-o", c.out().to_str().unwrap(), "--encoder", "aom", src.to_str().unwrap()]);
    r.ok().has("libaom cpu-used 4").has("verifying: the whole video against its source").has("encoding again:").lacks("spot check at");
    let rep = c.report("weak");
    assert_eq!(rep["encoder"], "aom", "{rep}");
    assert!(rep["svt_params"].as_str().unwrap().starts_with("encoder=libaom-av1:cpu-used=4:"), "{rep}");
    assert!(rep["notes"].to_string().contains("libaom settings: encoder=libaom-av1") && !rep["notes"].to_string().contains("SVT-AV1"), "{rep}");
    // Whole CRFs only: the search's trials, the encode, the stretches encoded again.
    let whole = |v: &Value| v.as_f64().is_some_and(|x| x.fract() == 0.0);
    assert!(whole(&rep["crf"]) && rep["search"].as_array().unwrap().iter().all(|t| whole(&t["crf"])), "{rep}");
    let w = &rep["whole"];
    let stretches = w["stretches"].as_array().unwrap();
    assert!(!stretches.is_empty() && stretches.iter().all(|s| whole(&s["crf"])), "{rep}");
    // The weak stretch is among them, and was lifted.
    assert!(stretches.iter().any(|s| s["start_secs"].as_f64().unwrap() <= 12.0 && s["vmaf"].as_f64() > s["vmaf_before"].as_f64()), "{rep}");
    for field in ["mean_vmaf", "lowest_vmaf", "lowest_before", "mean_before", "floor", "secs"] {
        assert!(w[field].as_f64().is_some_and(f64::is_finite), "{field}: {rep}");
    }
    assert!(w["lowest_vmaf"].as_f64() > w["lowest_before"].as_f64(), "{rep}");
    // The spliced video: every frame, in step with the source, GOPs where they were, and dav1d
    // reads it without a word.
    let out = c.out().join("weak.mp4");
    assert_eq!(frames(&out), 288);
    assert_in_step(&out, &src, "1");
    assert_eq!(key_frames(&out), [0, 120, 240]);
    let o = Command::new(ffmpeg_bin()).args(["-v", "warning", "-nostdin", "-c:v", "libdav1d", "-i"]).arg(&out).args(["-f", "null", "-"]).output().unwrap();
    assert!(o.status.success() && o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
    // Its history line names libaom, which keeps it out of the estimates.
    let history = std::fs::read_to_string(c.dir.join("data/av1opt/history.jsonl")).unwrap();
    assert!(history.lines().count() == 1 && history.contains("\"encoder\":\"aom\""), "{history}");
}

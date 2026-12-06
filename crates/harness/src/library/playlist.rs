//! A reference library made from a YouTube playlist (architecture §4.27):
//! a course followed on video, read by every agent like a folder of
//! references.
//!
//! An import reads the playlist's list and writes one Markdown file per
//! video into `<config>/youtube/<playlist id>/` (device-local): what is
//! said in the video, tagged by time, as [`youtube::lecture`] gives it. A
//! file is named by its video's place in the playlist and its title
//! (`07 Lec 7 Solving Ax = 0.md`), and [`OUTLINE`] lists them all. That
//! folder is then imported like one the learner picked, so only the text
//! syncs, and search, reading and removal work as for any library. Every
//! file of a playlist library has the kind `guide` ([`super::kind_of`]).
//!
//! Importing the link again reads the list again. A video that already has
//! a file is not fetched again: it is found by the link inside the file, so
//! a video that moved in the playlist keeps its text under its new name.
//! New videos are fetched, and the files of videos gone from the playlist
//! are deleted, which takes them out of the library.
//!
//! The limits are [`youtube`]'s: captions hold the spoken words only, a
//! video without captions contributes its description alone, at most
//! [`youtube::MAX_PLAYLIST_VIDEOS`] videos are read, and the interface is
//! undocumented and may break. A video that can't be read (private,
//! deleted, refused) gets no file; the outline and the report say why.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tokio::task::JoinHandle;

use super::{import_source, ImportOptions, ImportProgress, ImportReport};
use crate::web::GuardedClient;
use crate::youtube::{self, Entry, Playlist, PlaylistInfo, Video};
use crate::{Error, Harness};

/// The folder in the device's settings that holds one folder per playlist.
const FOLDER: &str = "youtube";
/// The file that lists the playlist's videos, named so that
/// [`super::classify`] would sort it as a guide as well.
const OUTLINE: &str = "00 Course outline.md";
/// The wait between two videos, so a long playlist is not asked for in a
/// burst.
const PAUSE: Duration = Duration::from_millis(250);
/// Most characters of a title kept in a file name.
const NAME_CHARS: usize = 80;
/// The hidden file a lecture is written to before it gets its name.
const PART: &str = ".writing";

/// A video of the playlist that could not be read, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unread {
    pub title: String,
    pub reason: String,
}

/// What a playlist import did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistReport {
    #[serde(flatten)]
    pub import: ImportReport,
    /// Videos the playlist lists, the unread ones included.
    pub videos: usize,
    /// The videos with no file in the library, in the playlist's order.
    pub unread: Vec<Unread>,
    /// The playlist holds more than [`youtube::MAX_PLAYLIST_VIDEOS`]
    /// videos; the rest were left out.
    pub more: bool,
}

/// Where videos are read from and how long to wait between two: YouTube,
/// or a test's stand-in.
struct Site<'a> {
    client: &'a GuardedClient,
    api: &'a str,
    pause: Duration,
}

/// The playlist whose videos `source` holds, when it is a playlist's folder
/// on this device.
pub(super) fn of_source(config: &Path, source: &Path) -> Option<Playlist> {
    if source.parent()? != config.join(FOLDER) {
        return None;
    }
    Some(Playlist {
        id: source.file_name()?.to_str()?.to_owned(),
    })
}

/// `text` as part of a file name every platform accepts: the characters
/// Windows refuses and control characters become spaces, runs of whitespace
/// become one space, dots and spaces are trimmed from both ends, and at
/// most [`NAME_CHARS`] characters are kept.
fn clean(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let edge = |c: char| c == '.' || c == ' ';
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let clipped: String = joined.trim_matches(edge).chars().take(NAME_CHARS).collect();
    clipped.trim_end_matches(edge).to_owned()
}

/// Each video's file name, in the playlist's order: its place (from 1,
/// zero-padded to the count's width, at least two digits) and its title,
/// or its id when the title leaves nothing usable.
fn file_names(videos: &[Entry]) -> Vec<String> {
    let width = videos.len().to_string().len().max(2);
    videos
        .iter()
        .enumerate()
        .map(|(i, video)| {
            let title = [&video.title, &video.id]
                .into_iter()
                .map(|t| clean(t))
                .find(|t| !t.is_empty())
                .unwrap_or_else(|| "video".to_owned());
            format!("{:0width$} {title}.md", i + 1)
        })
        .collect()
}

/// The video a lecture file holds: the link that closes the
/// `YouTube video by …` line among its first lines.
fn video_of(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    BufReader::new(file)
        .lines()
        .take(4)
        .map_while(Result::ok)
        .find_map(|line| {
            let link = line.strip_prefix("YouTube video by ")?.rsplit(' ').next()?;
            Some(Video::from_url(link)?.id)
        })
}

/// The `.md` files of `source` that hold a video, by the video's id. An
/// empty or cut-off file holds none, so its video is fetched again.
fn held(source: &Path) -> Result<HashMap<String, PathBuf>, Error> {
    let mut found = HashMap::new();
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "md") {
            if let Some(id) = video_of(&path) {
                found.entry(id).or_insert(path);
            }
        }
    }
    Ok(found)
}

/// Give the files that already hold the playlist's videos the names its
/// order now asks for, and say which videos have a file. A file is moved
/// aside before it is moved in, so two videos that swapped places don't
/// overwrite each other.
fn place(source: &Path, videos: &[Entry], names: &[String]) -> Result<Vec<bool>, Error> {
    fs::create_dir_all(source)?;
    let mut held = held(source)?;
    let mut kept = Vec::with_capacity(videos.len());
    let mut moves = Vec::new();
    for (video, name) in videos.iter().zip(names) {
        let Some(at) = held.remove(&video.id) else {
            kept.push(false);
            continue;
        };
        kept.push(true);
        if at.file_name().is_some_and(|n| n == name.as_str()) {
            continue;
        }
        // The id was read out of a link, so it is safe in a file name.
        let aside = source.join(format!(".{}.md", video.id));
        fs::rename(&at, &aside)?;
        moves.push((aside, source.join(name)));
    }
    for (aside, to) in moves {
        fs::rename(aside, to)?;
    }
    Ok(kept)
}

/// Write one lecture under `name`. The text goes to a hidden file first: a
/// file found under a lecture's name is taken as whole on the next run.
fn write_lecture(source: &Path, name: &str, text: &str) -> Result<(), Error> {
    let part = source.join(PART);
    fs::write(&part, text)?;
    fs::rename(part, source.join(name))?;
    Ok(())
}

/// `YouTube playlist by MIT OpenCourseWare: <link>`; the owner is left out
/// when YouTube names none.
fn credit(info: &PlaylistInfo, link: &str) -> String {
    if info.owner.is_empty() {
        format!("YouTube playlist: {link}")
    } else {
        format!("YouTube playlist by {}: {link}", info.owner)
    }
}

/// The outline file: what the playlist is, what the lecture files hold and
/// leave out, and every video in order with its file, or with the reason
/// it has none (`reasons` holds one entry per video, `None` for a video
/// that was read).
fn outline(
    info: &PlaylistInfo,
    link: &str,
    names: &[String],
    reasons: &[Option<String>],
) -> String {
    let mut out = format!("# {}\n\n{}\n", info.title, credit(info, link));
    out.push_str(
        "\nEach lecture file holds what is said in its video, tagged by time (`[4:10]`). What the video shows (figures, a board, a demonstration) is not in it.\n",
    );
    if info.more {
        let _ = writeln!(
            out,
            "\nOnly the first {} videos of the playlist were read.",
            youtube::MAX_PLAYLIST_VIDEOS
        );
    }
    out.push('\n');
    for (i, video) in info.videos.iter().enumerate() {
        let _ = write!(out, "{}. {}", i + 1, video.title);
        if !video.length.is_empty() {
            let _ = write!(out, " ({})", video.length);
        }
        let _ = match &reasons[i] {
            None => write!(out, " — `{}`", names[i]),
            Some(reason) => write!(out, " — not read: {reason}"),
        };
        let _ = writeln!(out, " — https://www.youtube.com/watch?v={}", video.id);
    }
    out
}

/// Delete the `.md` files of `source` that this run's playlist does not
/// name: the files of videos gone from it, and whatever an interrupted run
/// left, its half-written lecture included.
fn prune(source: &Path, names: &[String], reasons: &[Option<String>]) -> Result<(), Error> {
    let named: HashSet<&str> = names
        .iter()
        .zip(reasons)
        .filter(|(_, reason)| reason.is_none())
        .map(|(name, _)| name.as_str())
        .chain([OUTLINE])
        .collect();
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str());
        let stale = match name {
            Some(PART) => true,
            Some(name) if named.contains(name) => false,
            _ => path.extension().is_some_and(|e| e == "md"),
        };
        if stale && path.is_file() {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// The result of file IO run off the async workers.
async fn join<T>(task: JoinHandle<Result<T, Error>>) -> Result<T, Error> {
    task.await
        .map_err(|e| Error::Invalid(format!("internal error ({e})")))?
}

/// Read the playlist `url` names into its folder under `config` and import
/// that folder into `repo`. `progress` gets `fetch` once per video, then
/// the folder import's own stages.
async fn import(
    repo: &Path,
    config: &Path,
    site: &Site<'_>,
    url: &str,
    options: ImportOptions,
    progress: &mut (dyn FnMut(&ImportProgress) + Send),
) -> Result<PlaylistReport, Error> {
    let list = Playlist::from_url(url).ok_or_else(|| {
        Error::Invalid(
            "that link names no YouTube playlist; a playlist's link has `list=` in it".into(),
        )
    })?;
    let info = youtube::playlist(site.client, &list, site.api)
        .await
        .map_err(Error::Invalid)?;
    if info.videos.is_empty() {
        return Err(Error::Invalid(format!(
            "the playlist `{}` lists no videos",
            info.title
        )));
    }
    let info = Arc::new(info);
    let names = Arc::new(file_names(&info.videos));
    let source = config.join(FOLDER).join(&list.id);
    let kept = join(tokio::task::spawn_blocking({
        let (source, info, names) = (source.clone(), Arc::clone(&info), Arc::clone(&names));
        move || place(&source, &info.videos, &names)
    }))
    .await?;

    let total = info.videos.len();
    let mut reasons: Vec<Option<String>> = Vec::with_capacity(total);
    let mut fetched = false;
    for (i, video) in info.videos.iter().enumerate() {
        progress(&ImportProgress {
            slug: String::new(),
            stage: "fetch",
            done: i,
            total,
            path: Some(video.title.clone()),
        });
        if kept[i] {
            reasons.push(None);
            continue;
        }
        if fetched {
            tokio::time::sleep(site.pause).await;
        }
        fetched = true;
        match youtube::lecture(site.client, &video.id, site.api).await {
            Ok(text) => {
                let (source, name) = (source.clone(), names[i].clone());
                join(tokio::task::spawn_blocking(move || {
                    write_lecture(&source, &name, &text)
                }))
                .await?;
                reasons.push(None);
            }
            Err(reason) => reasons.push(Some(reason)),
        }
    }
    let unread: Vec<Unread> = info
        .videos
        .iter()
        .zip(&reasons)
        .filter_map(|(video, reason)| {
            Some(Unread {
                title: video.title.clone(),
                reason: reason.clone()?,
            })
        })
        .collect();
    // A library with no lecture in it helps nobody, and every video failing
    // usually has one cause: say it instead of importing an outline alone.
    if unread.len() == total {
        return Err(Error::Invalid(format!(
            "none of the playlist's videos could be read: {}",
            unread[0].reason
        )));
    }

    // The folder import reports its progress from a blocking thread.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::task::spawn_blocking({
        let (repo, config, info) = (repo.to_owned(), config.to_owned(), Arc::clone(&info));
        let link = list.link();
        move || -> Result<ImportReport, Error> {
            fs::write(
                source.join(OUTLINE),
                outline(&info, &link, &names, &reasons),
            )?;
            prune(&source, &names, &reasons)?;
            let description = format!(
                "{}. What each lecture says, tagged by time, and a course outline.",
                credit(&info, &link)
            );
            import_source(
                &repo,
                &config,
                &source,
                info.title.clone(),
                Some(description),
                options,
                &mut |p: &ImportProgress| {
                    let _ = tx.send(p.clone());
                },
            )
        }
    });
    while let Some(p) = rx.recv().await {
        progress(&p);
    }
    Ok(PlaylistReport {
        import: join(task).await?,
        videos: total,
        unread,
        more: info.more,
    })
}

impl Harness {
    /// Import a YouTube playlist as a reference library: one file per video
    /// holding what is said in it, tagged by time, and a course outline.
    /// Importing a playlist this device imported before fetches only its
    /// new videos and drops the ones gone from it. A video that can't be
    /// read is left out and named in the report. Desktop only, like every
    /// import. `progress` gets `fetch` once per video, then the folder
    /// import's stages.
    pub async fn library_import_playlist(
        &self,
        url: &str,
        options: ImportOptions,
        progress: &mut (dyn FnMut(&ImportProgress) + Send),
    ) -> Result<PlaylistReport, Error> {
        self.library_desktop_only()?;
        let site = Site {
            client: &self.web,
            api: youtube::API,
            pause: PAUSE,
        };
        let report = import(
            &self.repo,
            &self.config_dir,
            &site,
            url.trim(),
            options,
            progress,
        )
        .await?;
        self.sync_in_background();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::library::tests::temp;
    use crate::library::{classify, load, search, Kind};
    use crate::youtube::fixtures::{lockup, player, serve, web, Route, WRITTEN};

    const LINK: &str = "https://www.youtube.com/playlist?list=PL49CF3715CB9EF31D";
    const SLUG: &str = "18-06-linear-algebra";
    const GEOMETRY: (&str, &str) = ("aaaaaaaaaaa", "Lec 1 | The geometry of linear equations");
    const ELIMINATION: (&str, &str) = ("bbbbbbbbbbb", "Lec 2 | Elimination with matrices");
    /// A lecture whose title names an exam and questions: still a lecture.
    const REVIEW: (&str, &str) = ("ccccccccccc", "Lec 3 | Exam 1 review questions");
    const FACTORS: (&str, &str) = ("ddddddddddd", "Lec 4 | Factorization into A = LU");

    /// The playlist's list: these videos, each 39:49 long.
    fn listing(videos: &[(&str, &str)]) -> Route {
        let items: Vec<_> = videos
            .iter()
            .map(|(id, title)| lockup("VIDEO", id, title, "39:49"))
            .collect();
        let body = json!({
            "metadata": { "playlistMetadataRenderer": { "title": "18.06 Linear Algebra" } },
            "sidebar": { "videoOwnerRenderer": { "title": { "runs": [{ "text": "by MIT OCW" }] } } },
            "contents": items,
        });
        ("/browse", 200, body.to_string())
    }

    /// A video with written captions, answering the requests `route` fits.
    fn readable(route: &'static str) -> Route {
        let tracks = json!([{ "baseUrl": "{base}/captions", "languageCode": "en" }]);
        (route, 200, player(tracks))
    }

    fn captions() -> Route {
        ("/captions", 200, WRITTEN.into())
    }

    async fn run(
        base: &str,
        repo: &Path,
        config: &Path,
        url: &str,
        progress: &mut (dyn FnMut(&ImportProgress) + Send),
    ) -> Result<PlaylistReport, Error> {
        let client = web();
        let site = Site {
            client: &client,
            api: base,
            pause: Duration::ZERO,
        };
        import(repo, config, &site, url, ImportOptions::default(), progress).await
    }

    fn paths(repo: &Path) -> Vec<String> {
        let lib = load(repo, SLUG).unwrap().unwrap();
        lib.files.into_iter().map(|f| f.path).collect()
    }

    fn outline_text(repo: &Path) -> String {
        let path = format!("library/{SLUG}/text/{OUTLINE}.md");
        fs::read_to_string(repo.join(path)).unwrap()
    }

    #[tokio::test]
    async fn a_playlist_becomes_a_library_of_what_each_lecture_says() {
        let (repo, config) = (temp("repo"), temp("config"));
        let gone = json!({
            "playabilityStatus": { "status": "ERROR", "reason": "This video is unavailable" },
        });
        let (base, _) = serve(vec![
            listing(&[GEOMETRY, ELIMINATION, REVIEW]),
            ("/player#bbbbbbbbbbb", 200, gone.to_string()),
            readable("/player"),
            captions(),
        ]);
        let mut stages = Vec::new();
        let report = run(&base, &repo, &config, LINK, &mut |p| {
            stages.push((p.stage, p.done, p.total, p.path.clone()));
        })
        .await
        .unwrap();

        // The report: one library, and the video that could not be read.
        assert_eq!(report.videos, 3);
        assert!(!report.more);
        assert_eq!(report.unread.len(), 1, "{:?}", report.unread);
        assert_eq!(report.unread[0].title, ELIMINATION.1);
        assert!(
            report.unread[0]
                .reason
                .contains("This video is unavailable"),
            "{:?}",
            report.unread
        );
        let library = &report.import.library;
        assert_eq!(
            (library.slug.as_str(), library.name.as_str()),
            (SLUG, "18.06 Linear Algebra")
        );
        assert_eq!(
            library.description,
            format!(
                "YouTube playlist by MIT OCW: {LINK}. What each lecture says, tagged by time, and a course outline."
            )
        );
        assert_eq!(library.playlist.as_deref(), Some(LINK));
        assert_eq!(report.import.added, 3);

        // The library: the outline and the two lectures that were read, all
        // guides, the one about an exam's questions included.
        let lib = load(&repo, SLUG).unwrap().unwrap();
        let files: Vec<_> = (lib.files.iter())
            .map(|f| (f.path.as_str(), f.kind))
            .collect();
        assert_eq!(
            files,
            [
                (OUTLINE, Kind::Guide),
                ("01 Lec 1 The geometry of linear equations.md", Kind::Guide),
                ("03 Lec 3 Exam 1 review questions.md", Kind::Guide),
            ]
        );
        assert!(!config
            .join("youtube/PL49CF3715CB9EF31D/02 Lec 2 Elimination with matrices.md")
            .exists());

        // What is said in a lecture is found by a search.
        let found = search(&repo, &config, "the heart of the subject", None, None).unwrap();
        assert!(
            found.contains(&format!(
                "{SLUG}/01 Lec 1 The geometry of linear equations.md:"
            )) && found.contains("(guide)"),
            "{found}"
        );

        // The outline lists all three in order, and is a guide by its name
        // alone.
        let outline = outline_text(&repo);
        assert!(
            outline.starts_with(&format!(
                "# 18.06 Linear Algebra\n\nYouTube playlist by MIT OCW: {LINK}\n"
            )),
            "{outline}"
        );
        let entries: Vec<&str> = outline.lines().filter(|l| l.contains("watch?v=")).collect();
        assert_eq!(entries.len(), 3, "{outline}");
        assert_eq!(
            entries[0],
            "1. Lec 1 | The geometry of linear equations (39:49) — `01 Lec 1 The geometry of linear equations.md` — https://www.youtube.com/watch?v=aaaaaaaaaaa"
        );
        assert!(
            entries[1].starts_with("2. Lec 2 | Elimination with matrices (39:49) — not read: ")
                && entries[1].contains("This video is unavailable")
                && entries[1].ends_with(" — https://www.youtube.com/watch?v=bbbbbbbbbbb"),
            "{outline}"
        );
        assert_eq!(
            entries[2],
            "3. Lec 3 | Exam 1 review questions (39:49) — `03 Lec 3 Exam 1 review questions.md` — https://www.youtube.com/watch?v=ccccccccccc"
        );
        assert_eq!(
            classify(OUTLINE, "18.06 Linear Algebra", &outline),
            Kind::Guide
        );

        // Progress: one `fetch` per video, then the folder import's stages.
        let fetches: Vec<_> = (stages.iter())
            .take_while(|s| s.0 == "fetch")
            .map(|s| (s.1, s.2, s.3.as_deref()))
            .collect();
        assert_eq!(
            fetches,
            [
                (0, 3, Some(GEOMETRY.1)),
                (1, 3, Some(ELIMINATION.1)),
                (2, 3, Some(REVIEW.1)),
            ]
        );
        assert_eq!(stages[3].0, "scan");
        assert_eq!(stages.last().unwrap().0, "done");
    }

    #[tokio::test]
    async fn importing_again_fetches_only_new_videos_and_drops_removed_ones() {
        let (repo, config) = (temp("repo"), temp("config"));
        let (first, _) = serve(vec![
            listing(&[GEOMETRY, ELIMINATION, REVIEW]),
            readable("/player"),
            captions(),
        ]);
        run(&first, &repo, &config, LINK, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(paths(&repo).len(), 4);

        // The playlist lost its second video and gained a fourth.
        let (second, seen) = serve(vec![
            listing(&[GEOMETRY, REVIEW, FACTORS]),
            readable("/player"),
            captions(),
        ]);
        let report = run(&second, &repo, &config, LINK, &mut |_| {})
            .await
            .unwrap();
        {
            let seen = seen.lock().unwrap();
            let asked: Vec<_> = (seen.iter())
                .map(|(path, body)| (path.as_str(), body.contains(FACTORS.0)))
                .collect();
            assert_eq!(
                asked,
                [("/browse", false), ("/player", true), ("/captions", false)]
            );
        }

        // The same library: the lost video's lecture is gone from it, and
        // the one behind it moved up with its text.
        assert_eq!(report.import.library.slug, SLUG);
        assert!(report.unread.is_empty(), "{:?}", report.unread);
        assert_eq!(
            paths(&repo),
            [
                OUTLINE,
                "01 Lec 1 The geometry of linear equations.md",
                "02 Lec 3 Exam 1 review questions.md",
                "03 Lec 4 Factorization into A = LU.md",
            ]
        );
        let text = repo.join(format!("library/{SLUG}/text"));
        assert!(!text
            .join("02 Lec 2 Elimination with matrices.md.md")
            .exists());
        let moved = fs::read_to_string(text.join("02 Lec 3 Exam 1 review questions.md.md"));
        assert!(
            moved
                .as_deref()
                .is_ok_and(|t| t.contains("watch?v=ccccccccccc")),
            "{moved:?}"
        );
        let outline = outline_text(&repo);
        assert!(
            !outline.contains("Elimination") && outline.contains("3. Lec 4 | Factorization"),
            "{outline}"
        );
        let left: Vec<_> = fs::read_dir(config.join("youtube/PL49CF3715CB9EF31D"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left.len(), 4, "{left:?}");
    }

    #[tokio::test]
    async fn a_link_without_a_playlist_is_refused_before_any_request() {
        let (repo, config) = (temp("repo"), temp("config"));
        let (base, seen) = serve(vec![]);
        let err = run(
            &base,
            &repo,
            &config,
            "https://www.youtube.com/watch?v=aaaaaaaaaaa",
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(
            matches!(&err, Error::Invalid(m) if m.contains("list=")),
            "{err}"
        );
        assert!(seen.lock().unwrap().is_empty());
        assert!(!config.join(FOLDER).exists());
    }

    #[test]
    fn a_title_becomes_a_file_name_every_platform_accepts() {
        let entry = |title: &str| Entry {
            id: "aaaaaaaaaaa".into(),
            title: title.into(),
            length: String::new(),
        };
        let names = file_names(&[
            entry("Q&A: what is 1/2 * 3? <live>"),
            entry(" ...\t"),
            entry(&"x".repeat(200)),
        ]);
        assert_eq!(names[0], "01 Q&A what is 1 2 3 live.md");
        assert_eq!(names[1], "02 aaaaaaaaaaa.md");
        assert_eq!(names[2], format!("03 {}.md", "x".repeat(NAME_CHARS)));
        // A hundred videos take three digits, so the files still sort in
        // the playlist's order.
        let many: Vec<Entry> = (0..100).map(|_| entry("t")).collect();
        assert_eq!(file_names(&many)[6], "007 t.md");
    }
}

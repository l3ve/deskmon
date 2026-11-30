use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assignment {
    pub id: String,
    pub category: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PreviewItem {
    pub id: String,
    pub selection_key: String,
    pub source: String,
    pub target: String,
    pub existing_directory: bool,
    pub skip_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum ItemStatus {
    Moved,
    Restored,
    Skipped,
    Failed,
    Unattempted,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ItemResult {
    pub source: String,
    pub target: String,
    pub status: ItemStatus,
    pub reason: Option<String>,
}

pub(super) use platform::{
    apply, plan, scan, undo, Candidate, Folder, Plan, ScanOutcome, UndoRecord,
};

#[cfg(target_os = "macos")]
mod platform {
    use super::{Assignment, ItemResult, ItemStatus, PreviewItem};
    use serde::Serialize;
    use std::{
        collections::{HashMap, HashSet},
        ffi::{CStr, CString, OsStr, OsString},
        fs, io,
        mem::MaybeUninit,
        os::{
            fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
            unix::ffi::{OsStrExt, OsStringExt},
        },
        path::{Component, Path, PathBuf},
        ptr::NonNull,
        sync::{
            atomic::{AtomicBool, AtomicU64, Ordering},
            Arc,
        },
    };

    const MAX_CANDIDATES: usize = 300;
    const ROOT_UNAVAILABLE: &str = "授权文件夹已移动、替换或无法访问。";
    const SOURCE_CHANGED: &str = "文件已改名、移走或发生变化。";
    const DIRECTORY_CHANGED: &str = "分类目录已改名、移走或替换。";
    const MOVE_NOT_VERIFIED: &str = "移动时文件位置发生变化，请检查源位置和目标位置。";
    const TARGET_EXISTS: &str = "目标位置已有同名项目。";
    const OUTSIDE_VOLUME: &str = "分类目录与源文件不在同一磁盘卷。";
    const STOPPED: &str = "已停止余下操作。";
    const INAPPLICABLE_CATEGORY: &str = "分类位置需要是当前文件夹下的普通可见目录。";
    static SCAN_NUMBER: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Identity {
        device: u64,
        inode: u64,
        birth: (i64, i64),
    }

    impl From<&libc::stat> for Identity {
        fn from(stat: &libc::stat) -> Self {
            Self {
                device: stat.st_dev as u32 as u64,
                inode: stat.st_ino,
                birth: (stat.st_birthtime, stat.st_birthtime_nsec),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FileStamp {
        identity: Identity,
        size: i64,
        mode: libc::mode_t,
        flags: u32,
        modified: (i64, i64),
        changed: (i64, i64),
        finder_info: [u8; 32],
    }

    impl FileStamp {
        fn new(stat: &libc::stat, finder_info: [u8; 32]) -> Self {
            Self {
                identity: stat.into(),
                size: stat.st_size,
                mode: stat.st_mode,
                flags: stat.st_flags,
                modified: (stat.st_mtime, stat.st_mtime_nsec),
                changed: (stat.st_ctime, stat.st_ctime_nsec),
                finder_info,
            }
        }
    }

    #[derive(Debug)]
    struct Root {
        path: PathBuf,
        fd: OwnedFd,
        identity: Identity,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Folder(Arc<Root>);

    impl Folder {
        pub(crate) fn open(path: PathBuf) -> Result<Self, String> {
            if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
                return Err("请选择有效的本地文件夹。".into());
            }
            // macOS exposes standard paths such as /var through an alias. Resolve the
            // selected path's parent, then open the selected directory itself without links.
            let resolved = match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => {
                    fs::canonicalize(parent).map(|parent| parent.join(name))
                }
                _ => Ok(path),
            }
            .map_err(|_| ROOT_UNAVAILABLE.to_string())?;
            let fd = open_root_path(&resolved).map_err(|_| ROOT_UNAVAILABLE.to_string())?;
            let identity = Identity::from(&fd_stat(&fd).map_err(|_| ROOT_UNAVAILABLE.to_string())?);
            let path = descriptor_path(&fd).map_err(|_| ROOT_UNAVAILABLE.to_string())?;
            let folder = Self(Arc::new(Root { path, fd, identity }));
            folder.checked_root()?;
            Ok(folder)
        }

        pub(crate) fn identity(&self) -> (u64, u64) {
            let identity = self.0.identity;
            (identity.device, identity.inode)
        }

        pub(crate) fn same_location(&self, other: &Self) -> bool {
            self.0.identity == other.0.identity && self.0.path == other.0.path
        }

        pub(crate) fn name(&self) -> String {
            let path = &self.0.path;
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned()
        }

        fn checked_root(&self) -> Result<&OwnedFd, String> {
            let current = open_root_path(&self.0.path)
                .and_then(|fd| Ok((Identity::from(&fd_stat(&fd)?), descriptor_path(&fd)?)))
                .map_err(|_| ROOT_UNAVAILABLE.to_string())?;
            if current.0 == self.0.identity && current.1 == self.0.path {
                Ok(&self.0.fd)
            } else {
                Err(ROOT_UNAVAILABLE.into())
            }
        }
    }

    #[derive(Clone, Serialize)]
    pub(crate) struct Candidate {
        pub id: String,
        pub name: String,
        pub extension: String,
        #[serde(skip)]
        entry_name: CString,
        #[serde(skip)]
        stamp: FileStamp,
        #[serde(skip)]
        root: Identity,
    }

    pub(crate) enum ScanOutcome {
        Files(Vec<Candidate>),
        TooMany(usize),
    }

    pub(crate) fn scan(folder: &Folder, extensions: &[String]) -> Result<ScanOutcome, String> {
        let root = folder.checked_root()?;
        let extensions: HashSet<String> = extensions
            .iter()
            .map(|extension| extension.trim().trim_start_matches('.').to_lowercase())
            .collect();
        let scan_number = SCAN_NUMBER.fetch_add(1, Ordering::Relaxed);
        let mut entries =
            DirectoryEntries::open(root).map_err(|_| "无法读取所选文件夹。".to_string())?;
        let mut candidates = Vec::new();
        let mut count = 0;

        while let Some(name) = entries
            .next()
            .map_err(|_| "无法读取完整的文件清单。".to_string())?
        {
            let bytes = name.to_bytes();
            if bytes.starts_with(b".") {
                continue;
            }
            let path = Path::new(OsStr::from_bytes(bytes));
            let extension = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase();
            if !extensions.is_empty() && !extensions.contains(&extension) {
                continue;
            }

            let stat = match stat_at(root, &name) {
                Ok(Some(stat)) if is_regular(&stat) && stat.st_flags & libc::UF_HIDDEN == 0 => stat,
                Ok(_) => continue,
                Err(_) => return Err("无法读取完整的文件清单。".into()),
            };
            let info = match finder_info(root, Some(&name)) {
                Ok(info) => info,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => return Err("无法读取完整的文件清单。".into()),
            };
            if finder_hidden(&info) {
                continue;
            }

            count += 1;
            if count <= MAX_CANDIDATES {
                candidates.push(Candidate {
                    id: format!("{scan_number}-{count}"),
                    name: path.to_string_lossy().into_owned(),
                    extension,
                    entry_name: name,
                    stamp: FileStamp::new(&stat, info),
                    root: folder.0.identity,
                });
            }
        }

        folder.checked_root()?;
        if count > MAX_CANDIDATES {
            return Ok(ScanOutcome::TooMany(count));
        }
        candidates.sort_unstable_by(|left, right| left.entry_name.cmp(&right.entry_name));
        Ok(ScanOutcome::Files(candidates))
    }

    #[derive(Clone, PartialEq, Eq)]
    struct CategoryDirectory {
        name: CString,
        identity: Identity,
    }

    enum Category {
        Existing(CategoryDirectory),
        Missing(CString),
        Blocked,
    }

    struct PlanEntry {
        file: Candidate,
        category: Category,
    }

    pub(crate) struct Plan {
        pub items: Vec<PreviewItem>,
        entries: Vec<PlanEntry>,
        root: Identity,
    }

    pub(crate) fn plan(
        folder: &Folder,
        candidates: &[Candidate],
        assignments: Vec<Assignment>,
    ) -> Result<Plan, String> {
        let root = folder.checked_root()?;
        let candidates: HashMap<_, _> = candidates
            .iter()
            .map(|item| (item.id.as_str(), item))
            .collect();
        let mut ids = HashSet::new();
        let mut entries = Vec::with_capacity(assignments.len());
        let mut items = Vec::with_capacity(assignments.len());

        for assignment in assignments {
            let file = candidates
                .get(assignment.id.as_str())
                .filter(|file| file.root == folder.0.identity)
                .ok_or_else(|| "方案使用了当前扫描里不存在的文件 ID。".to_string())?;
            if !ids.insert(assignment.id.clone()) {
                return Err("同一个文件在方案里出现了多次。".into());
            }

            let requested = category_name(&assignment.category)?;
            let (category, skip_reason) = match stat_at(root, &requested) {
                Ok(None) => (Category::Missing(requested), None),
                Ok(Some(stat)) if is_directory(&stat) && stat.st_flags & libc::UF_HIDDEN == 0 => {
                    let identity = Identity::from(&stat);
                    match open_category(root, &requested, identity) {
                        Ok((directory, fd)) => {
                            let reason = match stat_at(&fd, &file.entry_name) {
                                Ok(None) => None,
                                Ok(Some(_)) => Some(TARGET_EXISTS.into()),
                                Err(_) => Some("无法检查目标位置。".into()),
                            };
                            (Category::Existing(directory), reason)
                        }
                        Err(issue) => (Category::Blocked, Some(issue.reason)),
                    }
                }
                Ok(Some(_)) => (Category::Blocked, Some(INAPPLICABLE_CATEGORY.into())),
                Err(error) if error.raw_os_error() == Some(libc::ENAMETOOLONG) => {
                    return Err("分类目录名太长。".into());
                }
                Err(_) => (Category::Blocked, Some("无法检查分类目录。".into())),
            };
            let target_name = match &category {
                Category::Existing(directory) => directory.name.to_string_lossy(),
                _ => assignment.category.as_str().into(),
            };
            let identity = file.stamp.identity;
            let (birth, birth_nanos) = identity.birth;
            let selection_key = format!(
                "{}:{}:{}:{}:{:02x?}",
                identity.device,
                identity.inode,
                birth,
                birth_nanos,
                file.entry_name.to_bytes()
            );
            items.push(PreviewItem {
                id: assignment.id,
                selection_key,
                source: file.name.clone(),
                target: format!("{target_name}/{}", file.name),
                existing_directory: matches!(category, Category::Existing(_)),
                skip_reason,
            });
            entries.push(PlanEntry {
                file: (*file).clone(),
                category,
            });
        }

        folder.checked_root()?;
        Ok(Plan {
            items,
            entries,
            root: folder.0.identity,
        })
    }

    struct UndoMove {
        entry_name: CString,
        category: CategoryDirectory,
        stamp: FileStamp,
        original: String,
        moved: String,
    }

    pub(crate) struct UndoRecord {
        folder: Folder,
        moves: Vec<UndoMove>,
        created_directories: Vec<CategoryDirectory>,
    }

    impl UndoRecord {
        pub(crate) fn len(&self) -> usize {
            self.moves.len()
        }

        pub(crate) fn folder_identity(&self) -> (u64, u64) {
            self.folder.identity()
        }
    }

    pub(crate) fn apply(
        folder: &Folder,
        plan: Plan,
        selected: &HashSet<String>,
        stop: &AtomicBool,
        mut update: impl FnMut(usize, usize),
    ) -> (Vec<ItemResult>, Option<UndoRecord>) {
        let mut created_directories = Vec::new();
        let mut moves = Vec::new();
        let mut unattempted =
            (plan.root != folder.0.identity).then_some(ROOT_UNAVAILABLE.to_string());
        let mut completed = 0;
        let total = plan
            .items
            .iter()
            .filter(|item| selected.contains(&item.id))
            .count();
        let mut results = Vec::with_capacity(total);

        for (item, entry) in plan.items.into_iter().zip(plan.entries) {
            if !selected.contains(&item.id) {
                if let Some(reason) = item.skip_reason {
                    results.push(item_result(
                        item.source,
                        item.target,
                        Err(ItemIssue::skipped(reason)),
                    ));
                }
                continue;
            }
            let result = match batch_root(folder, stop, &mut unattempted) {
                Ok(root) => {
                    let result = if let Some(reason) = item.skip_reason {
                        Err(ItemIssue::skipped(reason))
                    } else {
                        move_file(
                            folder,
                            root,
                            entry,
                            &mut created_directories,
                            &item.source,
                            &item.target,
                        )
                    };
                    update_progress(
                        &result,
                        &mut unattempted,
                        &mut completed,
                        total,
                        &mut update,
                    );
                    match result {
                        Ok(moved) => {
                            moves.push(moved);
                            Ok(ItemStatus::Moved)
                        }
                        Err(issue) => Err(issue),
                    }
                }
                Err(issue) => Err(issue),
            };
            results.push(item_result(item.source, item.target, result));
        }

        if moves.is_empty() {
            if unattempted.as_deref() != Some(ROOT_UNAVAILABLE) {
                remove_empty_directories(folder, &created_directories);
            }
            (results, None)
        } else {
            (
                results,
                Some(UndoRecord {
                    folder: folder.clone(),
                    moves,
                    created_directories,
                }),
            )
        }
    }

    pub(crate) fn undo(
        record: UndoRecord,
        stop: &AtomicBool,
        mut update: impl FnMut(usize, usize),
    ) -> Vec<ItemResult> {
        let mut results = Vec::with_capacity(record.moves.len());
        let mut unattempted = None;
        let mut completed = 0;
        let total = record.moves.len();

        for item in record.moves.into_iter().rev() {
            let result = batch_root(&record.folder, stop, &mut unattempted).and_then(|root| {
                let restored =
                    restore_file(&record.folder, root, &item).map(|()| ItemStatus::Restored);
                update_progress(
                    &restored,
                    &mut unattempted,
                    &mut completed,
                    total,
                    &mut update,
                );
                restored
            });
            results.push(item_result(item.moved, item.original, result));
        }

        if unattempted.is_none() {
            remove_empty_directories(&record.folder, &record.created_directories);
        }
        results
    }

    fn batch_root<'a>(
        folder: &'a Folder,
        stop: &AtomicBool,
        unattempted: &mut Option<String>,
    ) -> Result<&'a OwnedFd, ItemIssue> {
        if let Some(reason) = unattempted.as_ref() {
            return Err(ItemIssue::unattempted(reason.clone()));
        }
        if stop.load(Ordering::Relaxed) {
            *unattempted = Some(STOPPED.into());
            return Err(ItemIssue::unattempted(STOPPED));
        }
        folder.checked_root().map_err(|reason| {
            *unattempted = Some(reason.clone());
            ItemIssue::unattempted(reason)
        })
    }

    fn update_progress<T>(
        result: &Result<T, ItemIssue>,
        unattempted: &mut Option<String>,
        completed: &mut usize,
        total: usize,
        update: &mut impl FnMut(usize, usize),
    ) {
        if let Err(issue) = result {
            if issue.status == ItemStatus::Unattempted {
                *unattempted = Some(issue.reason.clone());
                return;
            }
        }
        *completed += 1;
        update(*completed, total);
    }

    fn item_result(
        source: String,
        target: String,
        result: Result<ItemStatus, ItemIssue>,
    ) -> ItemResult {
        let (status, reason) = match result {
            Ok(status) => (status, None),
            Err(issue) => (issue.status, Some(issue.reason)),
        };
        ItemResult {
            source,
            target,
            status,
            reason,
        }
    }

    struct ItemIssue {
        status: ItemStatus,
        reason: String,
    }

    impl ItemIssue {
        fn skipped(reason: impl Into<String>) -> Self {
            Self {
                status: ItemStatus::Skipped,
                reason: reason.into(),
            }
        }

        fn failed(reason: impl Into<String>) -> Self {
            Self {
                status: ItemStatus::Failed,
                reason: reason.into(),
            }
        }

        fn unattempted(reason: impl Into<String>) -> Self {
            Self {
                status: ItemStatus::Unattempted,
                reason: reason.into(),
            }
        }
    }

    fn move_file(
        folder: &Folder,
        root: &OwnedFd,
        entry: PlanEntry,
        created_directories: &mut Vec<CategoryDirectory>,
        source: &str,
        target: &str,
    ) -> Result<UndoMove, ItemIssue> {
        let file = entry.file;
        let fd = checked_file(root, &file.entry_name, &file.stamp)?;
        let directory = resolve_category(root, &entry.category, created_directories)?;
        let target_name = qualified_name(&directory, &file.entry_name);
        folder.checked_root().map_err(ItemIssue::unattempted)?;
        let destination = checked_category(root, &directory)?;
        check_file_entry(root, &file.entry_name, &file.stamp)?;
        rename_exclusive(
            root,
            (&file.entry_name, &target_name),
            (root, &destination),
            &file.entry_name,
        )?;

        // Renaming changes ctime. Read the post-rename ctime from the pinned file,
        // which still identifies the file we checked in the presence of path changes.
        let mut stamp = file.stamp;
        let stat = confirm_rename(&destination, &file.entry_name, &fd, stamp.identity)?;
        stamp.changed = (stat.st_ctime, stat.st_ctime_nsec);
        Ok(UndoMove {
            entry_name: file.entry_name,
            category: directory,
            stamp,
            original: source.to_owned(),
            moved: target.to_owned(),
        })
    }

    fn restore_file(folder: &Folder, root: &OwnedFd, item: &UndoMove) -> Result<(), ItemIssue> {
        let source = checked_category(root, &item.category)?;
        let file = checked_file(&source, &item.entry_name, &item.stamp)?;
        let source_name = qualified_name(&item.category, &item.entry_name);
        folder.checked_root().map_err(ItemIssue::unattempted)?;
        let source = checked_category(root, &item.category)?;
        check_file_entry(&source, &item.entry_name, &item.stamp)?;
        rename_exclusive(
            root,
            (&source_name, &item.entry_name),
            (&source, root),
            &item.entry_name,
        )?;
        confirm_rename(root, &item.entry_name, &file, item.stamp.identity)?;
        Ok(())
    }

    fn category_name(value: &str) -> Result<CString, String> {
        if value.trim().is_empty()
            || value.starts_with('.')
            || value
                .chars()
                .any(|ch| matches!(ch, '/' | '\\' | ':') || ch.is_control())
        {
            return Err("分类目录名必须是一个可见名称，不能包含路径分隔符。".into());
        }
        CString::new(value).map_err(|_| "分类目录名包含无效字符。".into())
    }

    fn resolve_category(
        root: &OwnedFd,
        category: &Category,
        created: &mut Vec<CategoryDirectory>,
    ) -> Result<CategoryDirectory, ItemIssue> {
        let name = match category {
            Category::Existing(directory) => return Ok(directory.clone()),
            Category::Missing(name) => name,
            Category::Blocked => return Err(ItemIssue::skipped(INAPPLICABLE_CATEGORY)),
        };

        if let Some(directory) = created.iter().find(|directory| directory.name == *name) {
            return Ok(directory.clone());
        }

        let stat = stat_at(root, name).map_err(|_| ItemIssue::failed("无法检查分类目录。"))?;
        if let Some(stat) = stat {
            let identity = Identity::from(&stat);
            // The filesystem can resolve a spelling variant to a directory already
            // created by this batch. Other directories that appeared are a plan change.
            let Some(directory) = created
                .iter()
                .find(|directory| directory.identity == identity)
            else {
                return Err(ItemIssue::skipped("预览后分类位置出现了新的项目。"));
            };
            return Ok(directory.clone());
        }

        let directory = create_category(root, name)?;
        created.push(directory.clone());
        Ok(directory)
    }

    fn create_category(root: &OwnedFd, name: &CStr) -> Result<CategoryDirectory, ItemIssue> {
        let mut random = [0u8; 16];
        unsafe { libc::arc4random_buf(random.as_mut_ptr().cast(), random.len()) };
        let staging = CString::new(format!(
            ".deskmon-organize-{:032x}",
            u128::from_ne_bytes(random)
        ))
        .expect("the staging name contains ASCII only");

        // Creating the directory in the authorized parent preserves its normal
        // umask and inherited ACL. The randomized hidden name binds an identity
        // before the visible category name is published.
        if unsafe { libc::mkdirat(root.as_raw_fd(), staging.as_ptr(), 0o777) } == -1 {
            return Err(ItemIssue::failed("无法新建分类目录。"));
        }
        let stat = stat_at(root, &staging)
            .map_err(|_| ItemIssue::failed("无法读取刚创建的分类目录。"))?
            .ok_or_else(|| ItemIssue::skipped(DIRECTORY_CHANGED))?;
        let identity = Identity::from(&stat);
        let pinned = open_at(root.as_raw_fd(), &staging, libc::O_SEARCH).and_then(|fd| {
            let stat = fd_stat(&fd)?;
            Ok((fd, Identity::from(&stat)))
        });
        let (_fd, pinned_identity) = match pinned {
            Ok(pinned) => pinned,
            Err(_) => {
                remove_matching_empty_directory(root, &staging, identity);
                return Err(ItemIssue::failed("无法访问刚创建的分类目录。"));
            }
        };
        if pinned_identity != identity || !directory_matches(root, &staging, identity) {
            return Err(ItemIssue::skipped(DIRECTORY_CHANGED));
        }
        if let Err(error) = rename_at(root, &staging, root, name, libc::RENAME_EXCL) {
            remove_matching_empty_directory(root, &staging, identity);
            return Err(if error.kind() == io::ErrorKind::AlreadyExists {
                ItemIssue::skipped("预览后分类位置出现了新的项目。")
            } else {
                ItemIssue::failed("无法新建分类目录。")
            });
        }
        open_category(root, name, identity).map(|(directory, _)| directory)
    }

    fn open_category(
        root: &OwnedFd,
        name: &CStr,
        expected: Identity,
    ) -> Result<(CategoryDirectory, OwnedFd), ItemIssue> {
        let root_stat = fd_stat(root).map_err(|_| ItemIssue::failed("无法读取授权文件夹。"))?;
        if expected.device != Identity::from(&root_stat).device {
            return Err(ItemIssue::skipped(OUTSIDE_VOLUME));
        }
        let fd = open_at(root.as_raw_fd(), name, libc::O_SEARCH).map_err(|error| {
            if error.kind() == io::ErrorKind::PermissionDenied {
                ItemIssue::failed("没有权限访问分类目录。")
            } else {
                ItemIssue::skipped(DIRECTORY_CHANGED)
            }
        })?;
        let stat = fd_stat(&fd).map_err(|_| ItemIssue::failed("无法读取分类目录。"))?;
        if Identity::from(&stat) != expected || !is_directory(&stat) {
            return Err(ItemIssue::skipped(DIRECTORY_CHANGED));
        }
        let path = descriptor_path(&fd).map_err(|_| ItemIssue::skipped(DIRECTORY_CHANGED))?;
        let actual_name = path
            .file_name()
            .ok_or_else(|| ItemIssue::skipped(DIRECTORY_CHANGED))?;
        let info = finder_info(&fd, None).map_err(|_| ItemIssue::failed("无法检查分类目录。"))?;
        if actual_name.as_bytes().starts_with(b".")
            || stat.st_flags & libc::UF_HIDDEN != 0
            || finder_hidden(&info)
        {
            return Err(ItemIssue::skipped(INAPPLICABLE_CATEGORY));
        }
        let name = CString::new(actual_name.as_bytes())
            .map_err(|_| ItemIssue::failed("分类目录名包含无效字符。"))?;
        Ok((
            CategoryDirectory {
                name,
                identity: expected,
            },
            fd,
        ))
    }

    fn checked_category(
        root: &OwnedFd,
        directory: &CategoryDirectory,
    ) -> Result<OwnedFd, ItemIssue> {
        let (found, fd) = open_category(root, &directory.name, directory.identity)?;
        if found.name == directory.name {
            Ok(fd)
        } else {
            Err(ItemIssue::skipped(DIRECTORY_CHANGED))
        }
    }

    fn checked_file(
        root: &OwnedFd,
        name: &CStr,
        expected: &FileStamp,
    ) -> Result<OwnedFd, ItemIssue> {
        check_file_entry(root, name, expected)?;
        // O_EVTONLY anchors the inode without opening the file for content reads.
        let fd = open_at(root.as_raw_fd(), name, libc::O_EVTONLY | libc::O_NONBLOCK)
            .map_err(file_lookup_issue)?;
        let stat = fd_stat(&fd).map_err(file_lookup_issue)?;
        let info = finder_info(&fd, None).map_err(file_lookup_issue)?;
        if FileStamp::new(&stat, info) == *expected {
            Ok(fd)
        } else {
            Err(ItemIssue::skipped(SOURCE_CHANGED))
        }
    }

    fn check_file_entry(
        root: &OwnedFd,
        name: &CStr,
        expected: &FileStamp,
    ) -> Result<(), ItemIssue> {
        let info = finder_info(root, Some(name)).map_err(file_lookup_issue)?;
        let stat = stat_at(root, name)
            .map_err(file_lookup_issue)?
            .ok_or_else(|| ItemIssue::skipped(SOURCE_CHANGED))?;
        if !is_regular(&stat) || Identity::from(&stat) != expected.identity {
            return Err(ItemIssue::skipped(SOURCE_CHANGED));
        }
        if FileStamp::new(&stat, info) == *expected {
            Ok(())
        } else {
            Err(ItemIssue::skipped(SOURCE_CHANGED))
        }
    }

    fn file_lookup_issue(error: io::Error) -> ItemIssue {
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR) => ItemIssue::skipped(SOURCE_CHANGED),
            Some(libc::EACCES | libc::EPERM) => ItemIssue::failed("没有权限访问文件。"),
            _ => ItemIssue::failed("无法检查文件状态。"),
        }
    }

    fn qualified_name(directory: &CategoryDirectory, name: &CStr) -> CString {
        let mut bytes = directory.name.to_bytes().to_vec();
        bytes.push(b'/');
        bytes.extend_from_slice(name.to_bytes());
        CString::new(bytes).expect("joining two C strings cannot introduce a NUL")
    }

    fn rename_exclusive(
        root: &OwnedFd,
        (source, target): (&CStr, &CStr),
        (source_dir, target_dir): (&OwnedFd, &OwnedFd),
        name: &CStr,
    ) -> Result<(), ItemIssue> {
        // Darwin's sys/stdio.h defines these bits, which libc does not expose.
        const RENAME_NOFOLLOW_ANY: libc::c_uint = 0x10;
        const RENAME_RESOLVE_BENEATH: libc::c_uint = 0x20;
        let result = rename_at(
            root,
            source,
            root,
            target,
            libc::RENAME_EXCL | RENAME_NOFOLLOW_ANY | RENAME_RESOLVE_BENEATH,
        );
        let result = match result {
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) => {
                // Older macOS versions lack the path resolution flags. Use the
                // checked directory descriptors with one component on each side.
                rename_at(source_dir, name, target_dir, name, libc::RENAME_EXCL)
            }
            result => result,
        };
        result.map_err(|error| match error.raw_os_error() {
            Some(libc::EEXIST | libc::ENOTEMPTY | libc::EISDIR) => {
                ItemIssue::skipped(TARGET_EXISTS)
            }
            Some(libc::EXDEV) => ItemIssue::skipped(OUTSIDE_VOLUME),
            Some(libc::ENOENT | libc::ENOTDIR) => ItemIssue::skipped(SOURCE_CHANGED),
            Some(libc::ELOOP) => ItemIssue::skipped(DIRECTORY_CHANGED),
            Some(libc::EACCES | libc::EPERM | libc::EROFS) => {
                ItemIssue::failed("没有权限移动文件。")
            }
            Some(libc::ENOTSUP | libc::EOPNOTSUPP) => ItemIssue::failed("磁盘卷不支持无覆盖移动。"),
            _ => ItemIssue::failed("系统未能移动此文件。"),
        })
    }

    fn rename_at(
        source_dir: &OwnedFd,
        source: &CStr,
        target_dir: &OwnedFd,
        target: &CStr,
        flags: libc::c_uint,
    ) -> io::Result<()> {
        let result = unsafe {
            libc::renameatx_np(
                source_dir.as_raw_fd(),
                source.as_ptr(),
                target_dir.as_raw_fd(),
                target.as_ptr(),
                flags,
            )
        };
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn confirm_rename(
        directory: &OwnedFd,
        name: &CStr,
        file: &OwnedFd,
        expected: Identity,
    ) -> Result<libc::stat, ItemIssue> {
        // Darwin does not provide a rename conditional on the source inode. Recheck
        // immediately before the syscall and confirm the result against the pinned file.
        let stat = fd_stat(file).map_err(|_| ItemIssue::failed(MOVE_NOT_VERIFIED))?;
        let entry = stat_at(directory, name)
            .map_err(|_| ItemIssue::failed(MOVE_NOT_VERIFIED))?
            .ok_or_else(|| ItemIssue::failed(MOVE_NOT_VERIFIED))?;
        if Identity::from(&stat) == expected && Identity::from(&entry) == expected {
            Ok(stat)
        } else {
            Err(ItemIssue::failed(MOVE_NOT_VERIFIED))
        }
    }

    fn remove_empty_directories(folder: &Folder, directories: &[CategoryDirectory]) {
        for directory in directories {
            let Ok(root) = folder.checked_root() else {
                break;
            };
            if checked_category(root, directory).is_ok() {
                remove_matching_empty_directory(root, &directory.name, directory.identity);
            }
        }
    }

    fn remove_matching_empty_directory(root: &OwnedFd, name: &CStr, identity: Identity) {
        // Darwin has no conditional unlink by inode. Minimize the gap after the
        // identity check. AT_REMOVEDIR refuses links and non-empty directories.
        if directory_matches(root, name, identity) {
            unsafe { libc::unlinkat(root.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
        }
    }

    fn directory_matches(root: &OwnedFd, name: &CStr, identity: Identity) -> bool {
        stat_at(root, name)
            .ok()
            .flatten()
            .is_some_and(|stat| is_directory(&stat) && Identity::from(&stat) == identity)
    }

    fn is_regular(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFREG
    }

    fn is_directory(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    fn finder_hidden(info: &[u8; 32]) -> bool {
        // FinderInfo stores kIsInvisible in the two big-endian flag bytes at offset 8.
        u16::from_be_bytes([info[8], info[9]]) & 0x4000 != 0
    }

    fn open_at(parent: libc::c_int, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::openat(
                parent,
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn open_root_path(path: &Path) -> io::Result<OwnedFd> {
        let mut fd = open_at(libc::AT_FDCWD, c"/", libc::O_SEARCH)?;
        for component in path.components() {
            match component {
                Component::RootDir => {}
                Component::Normal(name) => {
                    let name = CString::new(name.as_bytes())?;
                    fd = open_at(fd.as_raw_fd(), &name, libc::O_SEARCH)?;
                }
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        Ok(fd)
    }

    fn descriptor_path(fd: &OwnedFd) -> io::Result<PathBuf> {
        let mut buffer = [0; libc::PATH_MAX as usize];
        let result = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, buffer.as_mut_ptr()) };
        if result == -1 {
            return Err(io::Error::last_os_error());
        }
        let path = CStr::from_bytes_until_nul(&buffer)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        Ok(PathBuf::from(OsString::from_vec(
            path.to_bytes().to_owned(),
        )))
    }

    fn fd_stat(fd: &OwnedFd) -> io::Result<libc::stat> {
        let mut stat = MaybeUninit::uninit();
        if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { stat.assume_init() })
    }

    fn stat_at(dir: &OwnedFd, name: &CStr) -> io::Result<Option<libc::stat>> {
        let mut stat = MaybeUninit::uninit();
        let result = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result == 0 {
            Ok(Some(unsafe { stat.assume_init() }))
        } else {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(error)
            }
        }
    }

    fn finder_info(fd: &OwnedFd, entry: Option<&CStr>) -> io::Result<[u8; 32]> {
        let mut attributes = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_FNDRINFO,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        // The attribute buffer starts with its byte count, followed by 32 bytes of Finder info.
        let mut data = [0u32; 9];
        let attr = (&mut attributes as *mut libc::attrlist).cast();
        let output = data.as_mut_ptr().cast();
        let length = std::mem::size_of_val(&data);
        let result = unsafe {
            match entry {
                Some(name) => libc::getattrlistat(
                    fd.as_raw_fd(),
                    name.as_ptr(),
                    attr,
                    output,
                    length,
                    libc::FSOPT_NOFOLLOW.into(),
                ),
                None => libc::fgetattrlist(fd.as_raw_fd(), attr, output, length, 0),
            }
        };
        if result == -1 {
            let error = io::Error::last_os_error();
            if matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP)) {
                return Ok([0; 32]);
            }
            return Err(error);
        }
        if data[0] != length as u32 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut info = [0; 32];
        for (target, source) in info.chunks_exact_mut(4).zip(&data[1..]) {
            target.copy_from_slice(&source.to_ne_bytes());
        }
        Ok(info)
    }

    struct DirectoryEntries(NonNull<libc::DIR>);

    impl DirectoryEntries {
        fn open(root: &OwnedFd) -> io::Result<Self> {
            let fd = open_at(root.as_raw_fd(), c".", libc::O_DIRECTORY | libc::O_RDONLY)?;
            let dir = NonNull::new(unsafe { libc::fdopendir(fd.as_raw_fd()) })
                .ok_or_else(io::Error::last_os_error)?;
            // fdopendir owns the descriptor after a successful call.
            let _ = fd.into_raw_fd();
            Ok(Self(dir))
        }

        fn next(&mut self) -> io::Result<Option<CString>> {
            unsafe {
                *libc::__error() = 0;
                let entry = libc::readdir(self.0.as_ptr());
                if entry.is_null() {
                    return match *libc::__error() {
                        0 => Ok(None),
                        error => Err(io::Error::from_raw_os_error(error)),
                    };
                }
                Ok(Some(CStr::from_ptr((*entry).d_name.as_ptr()).to_owned()))
            }
        }
    }

    impl Drop for DirectoryEntries {
        fn drop(&mut self) {
            unsafe { libc::closedir(self.0.as_ptr()) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::{Assignment, ItemResult, PreviewItem};
    use serde::Serialize;
    use std::{collections::HashSet, path::PathBuf, sync::atomic::AtomicBool};

    const UNSUPPORTED: &str = "文件夹整理目前支持 macOS。";

    #[derive(Clone, Debug)]
    pub(crate) struct Folder;

    impl Folder {
        pub(crate) fn open(_path: PathBuf) -> Result<Self, String> {
            Err(UNSUPPORTED.into())
        }

        pub(crate) fn identity(&self) -> (u64, u64) {
            (0, 0)
        }

        pub(crate) fn same_location(&self, _other: &Self) -> bool {
            false
        }

        pub(crate) fn name(&self) -> String {
            String::new()
        }
    }

    #[derive(Clone, Serialize)]
    pub(crate) struct Candidate {
        pub id: String,
        pub name: String,
        pub extension: String,
    }

    #[allow(dead_code)]
    pub(crate) enum ScanOutcome {
        Files(Vec<Candidate>),
        TooMany(usize),
    }

    pub(crate) struct Plan {
        pub items: Vec<PreviewItem>,
    }

    pub(crate) fn scan(_folder: &Folder, _extensions: &[String]) -> Result<ScanOutcome, String> {
        Err(UNSUPPORTED.into())
    }

    pub(crate) fn plan(
        _folder: &Folder,
        _candidates: &[Candidate],
        _assignments: Vec<Assignment>,
    ) -> Result<Plan, String> {
        Err(UNSUPPORTED.into())
    }

    pub(crate) enum UndoRecord {}

    impl UndoRecord {
        pub(crate) fn len(&self) -> usize {
            match *self {}
        }

        pub(crate) fn folder_identity(&self) -> (u64, u64) {
            match *self {}
        }
    }

    pub(crate) fn apply(
        _folder: &Folder,
        _plan: Plan,
        _selected: &HashSet<String>,
        _stop: &AtomicBool,
        _update: impl FnMut(usize, usize),
    ) -> (Vec<ItemResult>, Option<UndoRecord>) {
        (Vec::new(), None)
    }

    pub(crate) fn undo(
        record: UndoRecord,
        _stop: &AtomicBool,
        _update: impl FnMut(usize, usize),
    ) -> Vec<ItemResult> {
        match record {}
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        fs,
        os::unix::fs::symlink,
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
    };
    use tempfile::tempdir;

    fn candidates(folder: &Folder, extensions: &[String]) -> Vec<Candidate> {
        match scan(folder, extensions).unwrap() {
            ScanOutcome::Files(items) => items,
            ScanOutcome::TooMany(count) => panic!("unexpected candidate count: {count}"),
        }
    }

    fn assign(folder: &Folder, category: &str) -> Plan {
        let files = candidates(folder, &[]);
        let assignments = files
            .iter()
            .map(|item| Assignment {
                id: item.id.clone(),
                category: category.to_string(),
            })
            .collect();
        plan(folder, &files, assignments).unwrap()
    }

    fn selected(plan: &Plan) -> HashSet<String> {
        plan.items
            .iter()
            .filter(|item| item.skip_reason.is_none())
            .map(|item| item.id.clone())
            .collect()
    }

    fn put(root: &Path, name: &str) {
        fs::write(root.join(name), name.as_bytes()).unwrap();
    }

    fn set_flags(path: &Path, flags: u32) {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};

        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::chflags(path.as_ptr(), flags) }, 0);
    }

    #[test]
    fn counts_only_eligible_top_level_files_and_filters_before_enforcing_the_limit() {
        let root = tempdir().unwrap();
        let folder = Folder::open(root.path().to_owned()).unwrap();
        for index in 0..299 {
            put(root.path(), &format!("{index}.txt"));
        }
        put(root.path(), "installer.DMG");
        put(root.path(), ".hidden.txt");
        symlink(root.path().join("0.txt"), root.path().join("linked.txt")).unwrap();
        fs::create_dir(root.path().join("nested")).unwrap();
        put(root.path(), "nested/inner.txt");

        assert_eq!(candidates(&folder, &[]).len(), 300);
        put(root.path(), "extra.txt");
        assert!(matches!(
            scan(&folder, &[]).unwrap(),
            ScanOutcome::TooMany(301)
        ));
        let filtered = candidates(&folder, &[".dmg".into()]);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "installer.DMG");
        let wire = serde_json::to_value(&filtered[0]).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"id": filtered[0].id, "name": "installer.DMG", "extension": "dmg"})
        );
    }

    #[test]
    fn rejects_invalid_categories_unknown_ids_and_duplicate_assignments() {
        let root = tempdir().unwrap();
        put(root.path(), "file.txt");
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let files = candidates(&folder, &[]);
        let make = |id: &str, category: &str| Assignment {
            id: id.into(),
            category: category.into(),
        };

        for category in [
            "",
            ".",
            "..",
            "../elsewhere",
            "/outside",
            "a/b",
            "a\\b",
            "a:b",
            "a\0b",
        ] {
            assert!(plan(&folder, &files, vec![make(&files[0].id, category)]).is_err());
        }
        assert!(plan(&folder, &files, vec![make("unknown", "分类")]).is_err());
        assert!(plan(
            &folder,
            &files,
            vec![make(&files[0].id, "分类"), make(&files[0].id, "另一个分类")],
        )
        .is_err());
    }

    #[test]
    fn preserves_existing_contents_when_a_target_appears_after_preview() {
        let root = tempdir().unwrap();
        put(root.path(), "a.txt");
        put(root.path(), "b.txt");
        fs::create_dir(root.path().join("Group")).unwrap();
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        assert!(preview.items.iter().all(|item| item.existing_directory));
        let selected = selected(&preview);

        put(root.path(), "Group/a.txt");
        let (results, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        assert_eq!(results[0].status, ItemStatus::Skipped);
        assert_eq!(results[1].status, ItemStatus::Moved);
        assert_eq!(
            fs::read(root.path().join("Group/a.txt")).unwrap(),
            b"Group/a.txt"
        );
        assert_eq!(fs::read(root.path().join("a.txt")).unwrap(), b"a.txt");
        let restored = undo(record.unwrap(), &AtomicBool::new(false), |_, _| {});
        assert_eq!(restored[0].status, ItemStatus::Restored);
        assert!(root.path().join("Group").is_dir());
    }

    #[test]
    fn uses_the_filesystems_case_rules_for_previewed_conflicts() {
        let root = tempdir().unwrap();
        put(root.path(), "a.txt");
        fs::create_dir(root.path().join("Group")).unwrap();
        put(root.path(), "Group/A.TXT");
        let case_insensitive = root.path().join("Group/a.txt").exists();
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");

        assert_eq!(preview.items[0].skip_reason.is_some(), case_insensitive);
    }

    #[test]
    fn does_not_follow_or_accept_replaced_category_directories() {
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        put(root.path(), "file.txt");
        symlink(outside.path(), root.path().join("Linked")).unwrap();
        fs::create_dir(root.path().join("Group")).unwrap();
        let folder = Folder::open(root.path().to_owned()).unwrap();
        assert!(assign(&folder, "Linked").items[0].skip_reason.is_some());

        let preview = assign(&folder, "Group");
        fs::rename(root.path().join("Group"), root.path().join("First")).unwrap();
        fs::create_dir(root.path().join("Group")).unwrap();
        let selected = selected(&preview);
        let (results, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        assert_eq!(results[0].status, ItemStatus::Skipped);
        assert!(record.is_none());
        assert!(root.path().join("file.txt").is_file());
        assert!(!root.path().join("Group/file.txt").exists());
    }

    #[test]
    fn checks_modified_files_and_stops_when_the_authorized_root_is_replaced() {
        let container = tempdir().unwrap();
        let root = container.path().join("Root");
        fs::create_dir(&root).unwrap();
        put(&root, "a.txt");
        put(&root, "b.txt");
        put(&root, "c.txt");
        let folder = Folder::open(root.clone()).unwrap();
        let preview = assign(&folder, "Group");
        fs::write(root.join("a.txt"), b"changed").unwrap();
        let selected = selected(&preview);
        let (results, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |done, _| {
                if done == 2 {
                    fs::rename(&root, container.path().join("Old")).unwrap();
                    fs::create_dir(&root).unwrap();
                }
            },
        );

        assert_eq!(
            results.iter().map(|item| item.status).collect::<Vec<_>>(),
            vec![
                ItemStatus::Skipped,
                ItemStatus::Moved,
                ItemStatus::Unattempted
            ]
        );
        assert_eq!(record.unwrap().len(), 1);
        assert!(container.path().join("Old/c.txt").is_file());
        assert!(!root.join("Group").exists());
    }

    #[test]
    fn restores_only_unchanged_files_and_removes_only_empty_batch_directories() {
        let root = tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            put(root.path(), name);
        }
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let files = candidates(&folder, &[]);
        let assignments = files
            .iter()
            .enumerate()
            .map(|(index, file)| Assignment {
                id: file.id.clone(),
                category: ["Blocked", "Filled", "Empty", "Modified"][index].into(),
            })
            .collect();
        let preview = plan(&folder, &files, assignments).unwrap();
        let selected = selected(&preview);
        let (_, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        fs::write(root.path().join("a.txt"), b"new").unwrap();
        put(root.path(), "Filled/another.txt");
        fs::write(root.path().join("Modified/d.txt"), b"changed").unwrap();

        let results = undo(record.unwrap(), &AtomicBool::new(false), |_, _| {});
        let status = |name: &str| {
            results
                .iter()
                .find(|item| item.target == name)
                .unwrap()
                .status
        };
        assert_eq!(status("a.txt"), ItemStatus::Skipped);
        assert_eq!(status("b.txt"), ItemStatus::Restored);
        assert_eq!(status("c.txt"), ItemStatus::Restored);
        assert_eq!(status("d.txt"), ItemStatus::Skipped);
        assert_eq!(fs::read(root.path().join("a.txt")).unwrap(), b"new");
        assert!(root.path().join("Filled/another.txt").is_file());
        assert!(!root.path().join("Empty").exists());
    }

    #[test]
    fn stops_after_an_in_progress_move_and_records_that_move_for_undo() {
        let root = tempdir().unwrap();
        put(root.path(), "a.txt");
        put(root.path(), "b.txt");
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        let selected = selected(&preview);
        let stop = AtomicBool::new(false);

        let (results, record) = apply(&folder, preview, &selected, &stop, |done, total| {
            assert_eq!(total, 2);
            if done == 1 {
                stop.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(results[0].status, ItemStatus::Moved);
        assert_eq!(results[1].status, ItemStatus::Unattempted);
        assert_eq!(record.unwrap().len(), 1);
        assert!(root.path().join("b.txt").is_file());
    }

    #[test]
    fn reports_an_os_failure_and_keeps_the_other_move_available_for_undo() {
        let root = tempdir().unwrap();
        put(root.path(), "a.txt");
        put(root.path(), "b.txt");
        let immovable = root.path().join("a.txt");
        set_flags(&immovable, libc::UF_IMMUTABLE);
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        let selected = selected(&preview);

        let (results, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        set_flags(&immovable, 0);

        assert_eq!(results[0].status, ItemStatus::Failed);
        assert_eq!(results[1].status, ItemStatus::Moved);
        let restored = undo(record.unwrap(), &AtomicBool::new(false), |_, _| {});
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].status, ItemStatus::Restored);
        assert!(immovable.is_file());
        assert!(!root.path().join("Group").exists());
    }

    #[test]
    fn leaves_a_replacement_directory_in_place_after_undo() {
        let root = tempdir().unwrap();
        put(root.path(), "file.txt");
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        let selected = selected(&preview);
        let (_, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        fs::rename(root.path().join("Group"), root.path().join("Original")).unwrap();
        fs::create_dir(root.path().join("Group")).unwrap();

        let results = undo(record.unwrap(), &AtomicBool::new(false), |_, _| {});
        assert_eq!(results[0].status, ItemStatus::Skipped);
        assert!(root.path().join("Original/file.txt").is_file());
        assert!(root.path().join("Group").is_dir());
    }

    #[test]
    fn shows_preview_skips_in_the_result_without_counting_unselected_rows() {
        let root = tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt"] {
            put(root.path(), name);
        }
        fs::create_dir(root.path().join("Group")).unwrap();
        put(root.path(), "Group/b.txt");
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        let selected = HashSet::from([preview.items[0].id.clone()]);
        let mut progress = Vec::new();

        let (results, _) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |done, total| {
                progress.push((done, total));
            },
        );

        assert_eq!(progress, vec![(1, 1)]);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].status, ItemStatus::Moved);
        assert_eq!(results[1].status, ItemStatus::Skipped);
        assert_eq!(results[1].source, "b.txt");
        assert!(results[1].reason.is_some());
        assert!(root.path().join("c.txt").is_file());
    }

    #[test]
    fn keeps_the_selection_key_on_rescan_without_reusing_file_ids() {
        let root = tempdir().unwrap();
        put(root.path(), "file.txt");
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let before = assign(&folder, "Before");
        let afterward = assign(&folder, "After");

        assert_eq!(
            before.items[0].selection_key,
            afterward.items[0].selection_key
        );
        assert_ne!(before.items[0].id, afterward.items[0].id);
    }

    #[test]
    fn a_reauthorized_renamed_folder_has_the_same_identity_but_a_new_location() {
        let container = tempdir().unwrap();
        let old_path = container.path().join("Original");
        let new_path = container.path().join("Renamed");
        fs::create_dir(&old_path).unwrap();
        put(&old_path, "file.txt");
        let original = Folder::open(old_path.clone()).unwrap();
        assert!(original.same_location(&Folder::open(old_path.clone()).unwrap()));

        fs::rename(&old_path, &new_path).unwrap();
        let renamed = Folder::open(new_path).unwrap();
        assert_eq!(original.identity(), renamed.identity());
        assert!(!original.same_location(&renamed));
        assert!(scan(&original, &[]).is_err());
        assert_eq!(candidates(&renamed, &[]).len(), 1);
    }

    #[test]
    fn excludes_files_hidden_with_finder_flags_and_rechecks_metadata_changes() {
        let root = tempdir().unwrap();
        put(root.path(), "hidden.txt");
        put(root.path(), "visible.txt");
        set_flags(&root.path().join("hidden.txt"), libc::UF_HIDDEN);
        let folder = Folder::open(root.path().to_owned()).unwrap();
        let preview = assign(&folder, "Group");
        assert_eq!(preview.items.len(), 1);
        let selected = selected(&preview);

        set_flags(&root.path().join("visible.txt"), libc::UF_HIDDEN);
        let (results, record) = apply(
            &folder,
            preview,
            &selected,
            &AtomicBool::new(false),
            |_, _| {},
        );
        assert_eq!(results[0].status, ItemStatus::Skipped);
        assert!(record.is_none());
        assert!(root.path().join("visible.txt").is_file());
    }
}

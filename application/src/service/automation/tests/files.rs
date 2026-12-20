//! 任务文件：写入、读回、删除、外部修改和坏文件

use super::*;

#[tokio::test]
async fn tasks_are_written_to_task_files() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    assert!(task.next_run_at.is_some());

    let entries = task_entries(&fixture.dir).await;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "每日公告");

    let mut changed = draft(vec![command("a1", "say bye", WhenUnmet::Skip)]);
    changed.name = "  晚间公告 ".into();
    let task = fixture
        .service
        .update(SERVER, &task.id, changed, None)
        .await
        .unwrap();
    assert_eq!(task.draft.name, "晚间公告");

    let listed = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, task.id);

    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    assert!(task_entries(&fixture.dir).await.is_empty());
}

#[tokio::test]
async fn invalid_tasks_are_rejected() {
    let fixture = Fixture::new(false).await;
    let error = fixture.service.create(draft(vec![])).await.unwrap_err();
    assert_eq!(error, AutomationServiceError::InvalidInput);

    let mut once = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    once.trigger = AutomationTrigger::Schedule {
        cron_expression: "0 0 4 1 1 * 2020".into(),
    };
    assert_eq!(
        fixture.service.create(once.clone()).await.unwrap_err(),
        AutomationServiceError::OncePassed
    );

    once.enabled = false;
    let task = fixture.service.create(once).await.unwrap();
    assert_eq!(task.draft.settings.max_runs, Some(1));
    assert_eq!(
        fixture
            .service
            .set_enabled(SERVER, &task.id, true)
            .await
            .unwrap_err(),
        AutomationServiceError::OncePassed
    );

    let mut other = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    other.server_id = "missing".into();
    assert_eq!(
        fixture.service.create(other).await.unwrap_err(),
        AutomationServiceError::ServerNotFound
    );
}

#[tokio::test]
async fn deleted_tasks_keep_their_records() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run_id = fixture.only_run(&task.id).await.id;

    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    let run = fixture
        .service
        .get_run(SERVER, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(run.task_deleted);
    assert_eq!(fixture.service.get(SERVER, &task.id).await.unwrap(), None);
}

#[tokio::test]
async fn a_task_being_deleted_accepts_no_triggers() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 删除时写文件期间的状态
    fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get_mut(&key(&task.id))
        .unwrap()
        .deleting = true;

    assert_eq!(
        fixture.service.run_now(SERVER, &task.id).await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert_eq!(
        fixture
            .service
            .trigger(&key(&task.id), schedule_trigger(), TriggerMode::Auto, None)
            .await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert!(fixture.host().commands().is_empty());
}

#[tokio::test]
async fn deleting_a_task_changed_outside_keeps_the_file() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 软件外面刚改过文件，还没重新读到
    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}\n# 外面加的一行\n")).unwrap();

    assert_eq!(
        fixture.service.delete(SERVER, &task.id, None).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(path.exists(), "外面改过的文件不能删");
    // 已经按文件现在的内容重新读过：再删就删了
    fixture
        .service
        .delete(SERVER, &task.id, None)
        .await
        .unwrap();
    assert!(!path.exists());
}

/// 删除绑定确认时看到的版本：之后文件在外面改过，不管软件已经读到（列表可能已经刷新）还是
/// 还没读到，都不删；同一个确认框再点一次也不删。按现在的版本重新确认才删。
#[tokio::test]
async fn deleting_checks_the_version_seen_when_confirming() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let seen = task.revision.clone();

    // 外面改名，软件已经重新读到：第一次、第二次都不删
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.reload().await;
    for _ in 0..2 {
        assert_eq!(
            fixture.service.delete(SERVER, &task.id, Some(&seen)).await,
            Err(AutomationServiceError::FileChanged)
        );
        // 改名后文件名也跟着变了：按任务看还在
        assert!(
            task_entries(&fixture.dir)
                .await
                .iter()
                .any(|entry| entry.id == task.id)
        );
    }
    let path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&task.id))
        .unwrap()
        .file
        .path
        .clone();

    // 外面同 ID 改了内容、软件还没读到：带着刚看到的版本也不删
    let now = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    fixture
        .edit_file(&task.id, |entry| entry.settings.max_runs = Some(7))
        .await;
    assert_eq!(
        fixture.service.delete(SERVER, &task.id, Some(&now)).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(path.exists());

    // 按现在的版本重新确认：删了
    let now = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap()
        .revision;
    fixture
        .service
        .delete(SERVER, &task.id, Some(&now))
        .await
        .unwrap();
    assert!(!path.exists());

    // 外面换成了别的任务（另一个 ID）、软件已经读到：原来那个不在了，新的留着
    let other = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let other_path = fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get(&key(&other.id))
        .unwrap()
        .file
        .path
        .clone();
    let text = std::fs::read_to_string(&other_path).unwrap();
    std::fs::write(&other_path, text.replace(&other.id, "replaced-outside")).unwrap();
    fixture.reload().await;
    assert_eq!(
        fixture
            .service
            .delete(SERVER, &other.id, Some(&other.revision))
            .await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert!(other_path.exists());
    assert!(
        fixture
            .service
            .get(SERVER, "replaced-outside")
            .await
            .unwrap()
            .is_some()
    );
}

/// 删除时文件已经不在原来的地方了（删了、移走了）：什么都不删，重新读一遍，告诉页面任务
/// 已经不在了；读不出来（没权限）时不知道文件现在是什么，不删。
#[tokio::test]
async fn deleting_checks_why_the_file_cannot_be_read() {
    let fixture = Fixture::new(false).await;
    async fn create(fixture: &Fixture) -> String {
        fixture
            .service
            .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
            .await
            .unwrap()
            .id
    }
    async fn path_of(fixture: &Fixture, task_id: &str) -> PathBuf {
        fixture
            .service
            .runtime
            .lock()
            .await
            .tasks
            .get(&key(task_id))
            .unwrap()
            .file
            .path
            .clone()
    }

    let gone = create(&fixture).await;
    std::fs::remove_file(path_of(&fixture, &gone).await).unwrap();
    assert_eq!(
        fixture.service.delete(SERVER, &gone, None).await,
        Err(AutomationServiceError::TaskNotFound)
    );
    assert_eq!(fixture.service.get(SERVER, &gone).await.unwrap(), None);

    // 移走（改了名字）：新的位置上的文件不删，任务还在，让页面刷新后重新确认
    let moved = create(&fixture).await;
    let from = path_of(&fixture, &moved).await;
    let to = from.with_file_name("移走了.yaml");
    std::fs::rename(&from, &to).unwrap();
    assert_eq!(
        fixture.service.delete(SERVER, &moved, None).await,
        Err(AutomationServiceError::FileChanged)
    );
    assert!(to.exists());
    assert!(fixture.service.get(SERVER, &moved).await.unwrap().is_some());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = create(&fixture).await;
        let path = path_of(&fixture, &locked).await;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = fixture.service.delete(SERVER, &locked, None).await;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(result, Err(AutomationServiceError::StorageFailed));
        assert!(path.exists(), "读不出来的文件不删");
        // 不是删到一半：还能照常触发
        assert!(
            !fixture
                .service
                .runtime
                .lock()
                .await
                .tasks
                .get(&key(&locked))
                .unwrap()
                .deleting
        );
    }
}

/// 删除到一半软件退出、暂存的文件放不回去（原处已经有了文件）：不覆盖、不改名，留在应用的
/// 暂存文件夹里，任务列表里列成文件问题，写明在哪。放得回去的照常放回、读进来。
#[tokio::test]
async fn task_files_left_aside_by_an_interrupted_delete_are_reported() {
    let fixture = Fixture::new(false).await;
    let tasks = task_store::tasks_dir(&fixture.dir);
    let removing = fixture.dir.join(".sealantern/automation/removing");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&removing).unwrap();
    let task = fixture
        .service
        .create(draft(vec![say("a", "hi")]))
        .await
        .unwrap();
    let path = std::fs::read_dir(&tasks)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    // 一份放得回去（原处没有了），一份放不回去（原处还在）
    std::fs::rename(&path, removing.join(format!("{name}.0badf00d"))).unwrap();
    std::fs::write(removing.join("other.yaml.12345678"), "x").unwrap();
    std::fs::write(tasks.join("other.yaml"), "version: 1\nid: other\nname: 别的\n").unwrap();
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert!(path.exists(), "放得回去的放回去了");
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .is_some()
    );
    let left: Vec<_> = problems
        .iter()
        .filter(|problem| problem.message.code == "file_left_after_delete")
        .collect();
    assert_eq!(left.len(), 1, "{problems:#?}");
    assert!(left[0].message.params["path"].ends_with("other.yaml.12345678"));
    assert!(removing.join("other.yaml.12345678").exists());
}

/// 手写的文件没超过上限就照常能用；在软件里改写（这里是停用，多写一行）后会超过的不写，
/// 说清楚是太大了，原来的文件不变。
#[tokio::test]
async fn rewriting_a_file_beyond_the_size_limit_keeps_the_original() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    // 总执行次数 1：后面还要看用完时自动停用写不进去的情况
    let set_text = |text: String| {
        move |entry: &mut AutomationTaskEntry| {
            entry.settings.max_runs = Some(1);
            if let AutomationAction::Command { text: old, .. } = &mut entry.actions[0] {
                *old = text;
            }
        }
    };
    let path = |fixture: &Fixture| {
        std::fs::read_dir(task_store::tasks_dir(&fixture.dir))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .unwrap()
    };
    // 先量出一个字的长度，再补到离上限只差 5 个字节
    fixture.edit_file(&task.id, set_text("x".into())).await;
    let one = std::fs::metadata(path(&fixture)).unwrap().len();
    let limit = task_store::FILE_MAX_BYTES;
    let filler = "x".repeat(usize::try_from(limit - 5 - one + 1).unwrap());
    fixture.edit_file(&task.id, set_text(filler)).await;
    let before = std::fs::read(path(&fixture)).unwrap();
    assert_eq!(before.len() as u64, limit - 5);
    fixture.reload().await;
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .is_some(),
        "没超过上限照常能用"
    );

    assert_eq!(
        fixture.service.set_enabled(SERVER, &task.id, false).await,
        Err(AutomationServiceError::TaskTooLarge)
    );
    assert_eq!(std::fs::read(path(&fixture)).unwrap(), before);
    assert!(
        fixture
            .service
            .get(SERVER, &task.id)
            .await
            .unwrap()
            .unwrap()
            .draft
            .enabled
    );

    // 用完次数自动停用也写不进去：内存里和文件一样还是启用，重新读文件不当成改回了启用，
    // 次数不清零，之后的自动触发照样忽略
    let task_key = key(&task.id);
    let accepted = fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await;
    assert_eq!(accepted.unwrap(), Accepted::Started);
    fixture.settle(&task.id).await;
    assert_eq!(std::fs::read(path(&fixture)).unwrap(), before);
    fixture.reload().await;
    assert_eq!(fixture.run_count(&task.id).await, 1);
    let accepted = fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await;
    assert_eq!(accepted.unwrap(), Accepted::Ignored);
}

#[tokio::test]
async fn a_full_reload_that_finds_outside_changes_tells_the_page() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.reload_all().await.unwrap();
    let mut changes = fixture.service.subscribe_changes();

    // 外面改了文件，先被定时的完整重读读到（不是每两秒的检查）
    fixture
        .edit_file(&task.id, |entry| entry.name = "外面改的".into())
        .await;
    fixture.service.reload_all().await.unwrap();
    let change = changes.try_recv().expect("读到变化要通知");
    assert_eq!((change.server_id.as_str(), change.task_id.as_str()), (SERVER, ""));

    // 之后每两秒的检查看到的已经是新的：不再通知；没变化的完整重读也不通知
    fixture.service.check_files().await;
    fixture.service.reload_all().await.unwrap();
    assert!(changes.try_recv().is_err());
}

#[tokio::test]
async fn an_update_after_a_reload_still_renames_and_recounts() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    fixture.service.run_now(SERVER, &task.id).await.unwrap();
    fixture.settle(&task.id).await;
    let run_id = fixture.only_run(&task.id).await.id;

    let mut changed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    changed.name = "新名字".into();
    changed.settings.max_runs = Some(5);
    // 写文件之后、比较之前碰上定时重读：内存里已经是改过的
    fixture
        .service
        .runtime
        .lock()
        .await
        .tasks
        .get_mut(&key(&task.id))
        .unwrap()
        .entry = AutomationTaskEntry::from_draft(task.id.clone(), changed.clone());

    let viewed = fixture
        .service
        .update(SERVER, &task.id, changed, None)
        .await
        .unwrap();
    assert_eq!(viewed.run_count, 0, "改了总执行次数要重新计数");
    let run = fixture
        .service
        .get_run(SERVER, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.task_name, "新名字");
}

/// 复制实例目录后，两台服务器有同 ID 的任务：各管各的，互不影响（R1）。
#[tokio::test]
async fn copied_instances_keep_tasks_with_the_same_id_apart() {
    const COPY: &str = "copy";
    let fixture = Fixture::new(false).await;
    let scheduled = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let on_start = fixture
        .service
        .create(on_event(
            matcher(AutomationEventKind::ServerStarted),
            vec![command("e1", "say started", WhenUnmet::Skip)],
        ))
        .await
        .unwrap();

    // 复制实例目录：副本里是同样的任务文件
    let copy_dir = fixture.dir.parent().unwrap().join(COPY);
    std::fs::create_dir_all(&copy_dir).unwrap();
    InstanceService::create(fixture.service.instance.as_ref(), spec_for(COPY, copy_dir.clone()))
        .await
        .unwrap();
    let copied_tasks = task_store::tasks_dir(&copy_dir);
    std::fs::create_dir_all(&copied_tasks).unwrap();
    for file in std::fs::read_dir(task_store::tasks_dir(&fixture.dir)).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), copied_tasks.join(file.file_name())).unwrap();
    }

    // 两边各读一份，定时重读之后也不会合成一个
    assert_eq!(fixture.service.list(COPY).await.unwrap().len(), 2);
    fixture.service.reload_all().await.unwrap();
    fixture.service.reload_all().await.unwrap();
    {
        let runtime = fixture.service.runtime.lock().await;
        let copy = runtime
            .tasks
            .get(&TaskKey::new(COPY, scheduled.id.clone()))
            .unwrap();
        let own = runtime.tasks.get(&key(&scheduled.id)).unwrap();
        assert_eq!(copy.dir, copy_dir);
        assert_eq!(own.dir, fixture.dir);
    }

    // 立即执行副本的任务：命令发给副本，记录写进副本的库
    fixture
        .host()
        .running
        .lock()
        .unwrap()
        .insert(COPY.into(), true);
    fixture.service.run_now(COPY, &scheduled.id).await.unwrap();
    for _ in 0..500 {
        if fixture
            .service
            .active_runs(COPY, &scheduled.id)
            .await
            .unwrap()
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(*fixture.host().command_servers.lock().unwrap(), vec![COPY.to_owned()]);
    let copy_runs = fixture
        .service
        .task_runs(COPY, &scheduled.id, None, 10)
        .await
        .unwrap();
    assert_eq!(copy_runs.runs.len(), 1);
    let own_runs = fixture
        .service
        .task_runs(SERVER, &scheduled.id, None, 10)
        .await
        .unwrap();
    assert!(own_runs.runs.is_empty());

    // 副本的进程事件只触发副本的任务
    let _stop = fixture.dispatch().await;
    let _ = fixture.host().lifecycle.send(ServerLifecycleEvent {
        instance_id: COPY.into(),
        kind: ServerLifecycleKind::Started,
        run: 99,
    });
    for _ in 0..500 {
        let page = fixture
            .service
            .task_runs(COPY, &on_start.id, None, 10)
            .await
            .unwrap();
        if !page.runs.is_empty()
            && fixture
                .service
                .active_runs(COPY, &on_start.id)
                .await
                .unwrap()
                .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = fixture
        .service
        .task_runs(COPY, &on_start.id, None, 10)
        .await
        .unwrap();
    assert_eq!(started.runs.len(), 1);
    let own_started = fixture
        .service
        .task_runs(SERVER, &on_start.id, None, 10)
        .await
        .unwrap();
    assert!(own_started.runs.is_empty());

    // 停用、删除副本的任务，原服的不变
    let disabled = fixture
        .service
        .set_enabled(COPY, &scheduled.id, false)
        .await
        .unwrap();
    assert!(!disabled.draft.enabled);
    let own = fixture
        .service
        .get(SERVER, &scheduled.id)
        .await
        .unwrap()
        .unwrap();
    assert!(own.draft.enabled);

    fixture
        .service
        .delete(COPY, &scheduled.id, None)
        .await
        .unwrap();
    assert!(
        fixture
            .service
            .get(COPY, &scheduled.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .service
            .get(SERVER, &scheduled.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(task_entries(&fixture.dir).await.len(), 2);
}

/// 改名时文件跟着改名；保存前文件被外面改过就拒绝保存，不覆盖。
#[tokio::test]
async fn task_files_follow_renames_and_refuse_stale_saves() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let tasks_dir = task_store::tasks_dir(&fixture.dir);
    assert!(tasks_dir.join("每日公告.yaml").is_file());

    let mut renamed = draft(vec![command("a1", "say hi", WhenUnmet::Skip)]);
    renamed.name = "晚间公告".into();
    let task = fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), Some(&task.revision))
        .await
        .unwrap();
    assert!(!tasks_dir.join("每日公告.yaml").exists());
    let path = tasks_dir.join("晚间公告.yaml");
    assert!(path.is_file());

    // 外面改了文件：旧的版本号保存被拒绝
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("say hi", "say changed");
    std::fs::write(&path, text).unwrap();
    let error = fixture
        .service
        .update(SERVER, &task.id, renamed.clone(), Some(&task.revision))
        .await
        .unwrap_err();
    assert_eq!(error, AutomationServiceError::FileChanged);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("say changed")
    );

    // 重新打开（拿到新版本号）就能保存
    let fresh = fixture
        .service
        .get(SERVER, &task.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(fresh.revision, task.revision);
    fixture
        .service
        .update(SERVER, &task.id, renamed, Some(&fresh.revision))
        .await
        .unwrap();
}

/// 软件外面改的、写坏的、重复 id 的文件：改的生效；坏的不运行、报出来，改好后恢复。
#[tokio::test]
async fn hand_edited_task_files() {
    let fixture = Fixture::new(false).await;
    let _ = fixture.service.list(SERVER).await.unwrap();
    fixture.service.reload_all().await.unwrap();
    let tasks_dir = task_store::tasks_dir(&fixture.dir);
    std::fs::create_dir_all(&tasks_dir).unwrap();
    let good = "version: 1\nid: hello\nname: 打招呼\ntrigger:\n  schedule: '0 0 4 * * *'\nsteps:\n  - command: say hi\n";
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();

    // 每两秒的检查会发现新文件
    fixture.service.check_files().await;
    let listed = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "hello");
    assert!(
        fixture
            .service
            .file_problems(SERVER)
            .await
            .unwrap()
            .is_empty()
    );

    // 写坏：任务不运行、不在列表里，问题带文件名和行列
    std::fs::write(tasks_dir.join("hello.yaml"), good.replace("- command", "- comand")).unwrap();
    fixture.service.check_files().await;
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].file, "hello.yaml");
    assert_eq!(problems[0].task_id.as_deref(), Some("hello"));
    assert_eq!(problems[0].message.code, "file_unknown_key");
    assert_eq!(problems[0].message.params["key"], "comand");
    assert_eq!(problems[0].line, Some(7));
    assert_eq!(
        fixture.service.run_now(SERVER, "hello").await.unwrap_err(),
        AutomationServiceError::TaskNotFound
    );

    // 改好后自动恢复
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();
    fixture.service.check_files().await;
    assert_eq!(fixture.service.list(SERVER).await.unwrap().len(), 1);

    // 内容检查不通过（空命令）：报出第几步
    std::fs::write(
        tasks_dir.join("hello.yaml"),
        good.replace("- command: say hi", "- wait: 1s\n  - command: ''"),
    )
    .unwrap();
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems[0].step, Some(2));
    std::fs::write(tasks_dir.join("hello.yaml"), good).unwrap();

    // 两个文件 id 重复：两个都不运行
    std::fs::write(tasks_dir.join("copy.yaml"), good).unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 2);
    assert!(
        problems
            .iter()
            .all(|problem| problem.message.code == "file_duplicate_id")
    );
    std::fs::remove_file(tasks_dir.join("copy.yaml")).unwrap();
    assert_eq!(fixture.service.list(SERVER).await.unwrap().len(), 1);
}

/// 文件有误的任务打开编辑：说清楚是文件有误（不说「不存在」），卡片上的问题带出第几步在哪一行。
#[tokio::test]
async fn a_task_with_a_broken_file_cannot_be_opened_and_points_at_the_line() {
    let fixture = Fixture::new(false).await;
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    // 第 2 步的循环次数超过上限：格式没错，内容检查不过
    let broken = text
        .replace("steps:\n", "steps:\n  - wait: 1m\n  - loop: '500'\n    do:\n      - wait: 1m\n");
    std::fs::write(&path, &broken).unwrap();

    assert_eq!(
        fixture.service.get(SERVER, &task.id).await,
        Err(AutomationServiceError::FileInvalid)
    );
    let problems = fixture.service.file_problems(SERVER).await.unwrap();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].step, Some(2));
    let line = broken
        .lines()
        .position(|line| line.contains("- loop:"))
        .unwrap() as u32
        + 1;
    assert_eq!(problems[0].line, Some(line));
    // 真的不存在的任务照旧是「没有」
    assert_eq!(fixture.service.get(SERVER, "no-such-task").await, Ok(None));
}

/// 任务文件没了（手删）：记录标成已删除；放回来以后去掉标记，已执行次数接着算（同一个 id
/// 就是同一个任务）。
#[tokio::test]
async fn vanished_task_files_mark_their_runs() {
    let fixture = Fixture::new(false).await;
    fixture.host().set_running(true);
    let task = fixture
        .service
        .create(draft(vec![command("a1", "say hi", WhenUnmet::Skip)]))
        .await
        .unwrap();
    let task_key = key(&task.id);
    fixture
        .service
        .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
        .await
        .unwrap();
    fixture.settle(&task.id).await;
    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    let text = std::fs::read_to_string(&path).unwrap();

    std::fs::remove_file(&path).unwrap();
    assert!(fixture.service.list(SERVER).await.unwrap().is_empty());
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(page.runs[0].task_deleted);

    std::fs::write(&path, text).unwrap();
    let tasks = fixture.service.list(SERVER).await.unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].run_count, 1, "放回来的是同一个任务，次数不清零");
    let page = fixture
        .service
        .task_runs(SERVER, &task.id, None, 10)
        .await
        .unwrap();
    assert!(!page.runs[0].task_deleted);
}

/// 执行中文件被外面删掉：这次跑完，排队的移出，不再接受触发（不然会一直排队、一直执行）。
#[tokio::test]
async fn a_running_task_whose_file_vanishes_stops_taking_triggers() {
    let fixture = Fixture::new(false).await;
    let mut queued = draft(vec![wait("w", 3600)]);
    queued.settings.when_running = WhenRunning::Queue;
    let task = fixture.service.create(queued).await.unwrap();
    let task_key = key(&task.id);
    let auto = || {
        fixture
            .service
            .trigger(&task_key, schedule_trigger(), TriggerMode::Auto, None)
    };
    assert_eq!(auto().await.unwrap(), Accepted::Started);
    fixture.first_step_started(&task.id).await;
    assert_eq!(auto().await.unwrap(), Accepted::Queued);

    let path = task_store::tasks_dir(&fixture.dir).join("每日公告.yaml");
    std::fs::remove_file(&path).unwrap();
    fixture.service.reload_all().await.unwrap();
    assert!(auto().await.is_err(), "no more triggers once the file is gone");
    let active = fixture.service.active_runs(SERVER, &task.id).await.unwrap();
    assert_eq!(active.len(), 1, "the queued run was dropped");
}

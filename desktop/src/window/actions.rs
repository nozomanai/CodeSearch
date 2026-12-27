use super::*;
use crate::{model, probe::METHODS, view::Filter};

pub(super) fn run(hwnd: HWND, action: Action) {
    if let Err(error) = dispatch(hwnd, action) {
        shell::error(Some(hwnd), &error);
    }
}

fn dispatch(hwnd: HWND, action: Action) -> Result<()> {
    let anchor = access(|app| app.buttons.anchor(action)).flatten();
    match action {
        Action::Page(p) => edit(|v| v.select(p)),
        Action::ServiceMenu => service_menu(hwnd, anchor)?,
        Action::Stop => submit(Change::Stop)?,
        Action::EditExtensions => edit(|v| {
            v.edit_settings(SettingsDraft::Extensions(v.controller.extensions().join(", ")));
        }),
        Action::EditIgnoreRules => edit(|v| {
            v.edit_settings(SettingsDraft::ignore(v.controller.ignore_rules()));
        }),
        Action::ResetSettings => edit(|v| {
            let draft = match v.draft {
                Some(SettingsDraft::Extensions(_)) =>
                    SettingsDraft::Extensions(codesearch::Config::DEFAULT_EXTENSIONS.join(", ")),
                Some(SettingsDraft::Ignore { .. }) => SettingsDraft::ignore(&Default::default()),
                None => return,
            };
            v.edit_settings(draft);
        }),
        Action::CancelSettings => edit(View::close_settings),
        Action::SaveSettings => {
            let change = access(|app| -> Result<Option<Change>> {
                let v = &mut app.view;
                if v.controller.busy() { return Ok(None); }
                let Some(draft) = &v.draft else { return Ok(None) };
                match draft {
                    SettingsDraft::Extensions(text) => {
                        let values = model::parse_extensions(text)?;
                        if v.controller.extensions() != values {
                            return Ok(Some(Change::Extensions(values)));
                        }
                    }
                    SettingsDraft::Ignore { directories, patterns } => {
                        let rules = model::parse_ignore_rules(directories, patterns);
                        if *v.controller.ignore_rules() != rules {
                            return Ok(Some(Change::IgnoreRules(rules)));
                        }
                    }
                }
                v.notice(format!("{}未变化", draft.title()));
                v.close_settings();
                app.invalidate();
                Ok(None)
            }).transpose()?.flatten();
            if let Some(change) = change {
                submit(change)?;
            }
        }
        Action::Rebuild => {
            if access(|a| a.view.controller.directories().is_empty()) == Some(true) {
                pick(hwnd, false)?;
            } else {
                submit(Change::Rebuild)?;
            }
        }
        Action::Pick(engine) => pick(hwnd, engine)?,
        Action::PickMenu => match shell::popup(hwnd, anchor, &[(1, "添加项目目录…"), (2, "添加引擎目录…")])? {
            1 => pick(hwnd, false)?,
            2 => pick(hwnd, true)?,
            _ => {}
        }
        Action::Row(i) => row_menu(hwnd, i, anchor)?,
        Action::Filter(filter) => edit(|v| { v.filter = filter; v.first = 0; }),
        Action::Previous | Action::Next => edit(|v| v.turn_page(action == Action::Next)),
        Action::Format(toml) => edit(|v| v.toml = toml),
        Action::CopyConfig => {
            let toml = access(|app| app.view.toml).unwrap_or_default();
            copy(&model::client_config(toml), "客户端配置已复制")?;
        }
        Action::Edit(_) => {}
        Action::RootMenu => {
            let names = access(|app| {
                let c = &app.view.controller;
                c.directories().iter().filter(|d| d.root.is_some() && c.running())
                    .map(|d| c.name(d)).collect::<Vec<_>>()
            }).unwrap_or_default();
            let mut labels = vec!["全部目录".to_owned()];
            labels.extend(names.iter().map(|s| s.replace('&', "&&")));
            if let Some(index) = choose(hwnd, anchor, &labels)? {
                edit(|v| {
                    v.probe.changed();
                    v.probe.form.root = index.checked_sub(1).map(|i| names[i].clone());
                });
            }
        }
        Action::PathMenu => {
            let labels = ["通配路径   filePattern   ·   Source/**/*.cpp".into(), "指定文件   file   ·   Source/Game.cpp".into()];
            if let Some(index) = choose(hwnd, anchor, &labels)? {
                edit(|v| {
                    v.probe.changed();
                    v.probe.form.exact = index == 1;
                    v.focus = Some(Field::Path);
                });
            }
        }
        Action::MultiQuery => edit(|v| {
            v.probe.changed();
            v.probe.form.multi_query ^= true;
            v.focus = Some(Field::Query);
        }),
        Action::CaseSensitive | Action::WholeWord | Action::MergeContext => edit(|v| {
            v.probe.changed();
            let f = &mut v.probe.form;
            match action {
                Action::CaseSensitive => f.case_sensitive ^= true,
                Action::WholeWord => f.whole_word ^= true,
                Action::MergeContext => f.blocks ^= true,
                _ => unreachable!(),
            }
        }),
        Action::ProtocolMenu => {
            if access(|app| app.view.probe.busy() || app.view.controller.busy()) == Some(true) {
                edit(|v| v.notice("请等待当前操作完成后再测试"));
                return Ok(());
            }
            let labels: Vec<_> = METHODS.iter().map(|(m, title)| format!("{title}    {m}")).collect();
            if let Some(index) = choose(hwnd, anchor, &labels)? {
                test(Call::Protocol(METHODS[index].0));
            }
        }
        Action::Test(call) => test(call),
        Action::ResetTest => edit(|v| {
            v.probe = Default::default();
            v.focus = Some(Field::Query);
        }),
        Action::Output(output) => edit(|v| v.probe.output = output),
        Action::PayloadOnly => edit(|v| v.probe.payload_only ^= true),
        Action::CopyOutput => {
            if let Some(text) = access(|app| app.view.probe.text().to_owned()) {
                copy(&text, "已复制当前内容")?;
            }
        }
        Action::Problem => {
            if let Some(error) = access(|app| app.view.controller.problem().map(String::from)).flatten() {
                anyhow::bail!("{error}");
            }
        }
    }
    Ok(())
}

fn test(call: Call) {
    access(|app| {
        if app.view.controller.busy() || app.view.probe.busy() { return; }
        app.view.probe.start(app.view.controller.host(), call);
        app.view.hover = None;
        app.schedule();
        app.invalidate();
    });
}

fn choose(hwnd: HWND, anchor: Option<POINT>, labels: &[String]) -> Result<Option<usize>> {
    let entries: Vec<_> = labels.iter().enumerate().map(|(i, s)| (i + 1, s.as_str())).collect();
    let choice = shell::popup(hwnd, anchor, &entries)?;
    Ok((choice as usize).checked_sub(1).filter(|&i| i < labels.len()))
}

fn copy(text: &str, notice: &str) -> Result<()> {
    clipboard_win::set_clipboard_string(text)
        .map_err(|e| anyhow::anyhow!("无法写入剪贴板，请稍后重试。\n{e}"))?;
    edit(|v| v.notice(notice));
    Ok(())
}

fn edit(f: impl FnOnce(&mut View)) {
    access(|app| {
        f(&mut app.view);
        app.view.hover = None;
        app.invalidate();
    });
}

pub(super) fn submit(change: Change) -> Result<()> {
    access(|app| -> Result<()> {
        let reset = matches!(change, Change::Add(..) | Change::SwitchType(_));
        let saving = matches!(change, Change::Extensions(_) | Change::IgnoreRules(_));
        app.view.controller.submit(change)?;
        app.view.saving_settings = saving;
        app.view.probe.changed();
        app.view.probe.form.root = None;
        if reset {
            app.view.select(Page::Index);
            app.view.filter = Filter::All;
            app.view.first = 0;
        }
        app.view.notice = None;
        app.schedule();
        app.invalidate();
        Ok(())
    }).unwrap_or(Ok(()))
}

fn pick(hwnd: HWND, engine: bool) -> Result<()> {
    let paths = shell::choose_folders(hwnd, engine)?;
    if !paths.is_empty() { submit(Change::Add(paths, engine))?; }
    Ok(())
}

fn row_menu(hwnd: HWND, index: usize, anchor: Option<POINT>) -> Result<()> {
    let Some(dir) = access(|app| app.view.controller.directories().get(index).cloned()).flatten()
        else { return Ok(()) };
    let kind = if dir.engine { "设为项目目录" } else { "设为引擎目录" };
    let items = [(1, "打开文件夹"), (2, "复制完整路径"), (0, ""), (3, kind), (4, "从索引移除…")];
    match shell::popup(hwnd, anchor, &items)? {
        1 => shell::explore(hwnd, &dir.path)?,
        2 => copy(&dir.path.to_string_lossy(), "目录路径已复制")?,
        3 => submit(Change::SwitchType(index))?,
        4 => {
            let message = format!("从索引中移除此目录？\n\n{}\n\n磁盘上的文件会完整保留。", dir.path.display());
            if shell::confirm(hwnd, &message) { submit(Change::Remove(index))?; }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn service_menu(hwnd: HWND, anchor: Option<POINT>) -> Result<()> {
    let (has_dirs, active) = access(|app| {
        let ctrl = &app.view.controller;
        (!ctrl.directories().is_empty(), ctrl.running())
    }).unwrap_or_default();
    let mut items = Vec::new();
    if anchor.is_none() { items.extend([(1, "打开控制面板"), (0, "")]); }
    items.extend([(2, "添加项目目录…"), (3, "添加引擎目录…")]);
    if has_dirs {
        items.push((0, ""));
        items.push((4, if active { "重建索引" } else { "启动索引" }));
        if active { items.push((5, "停止索引并释放内存")); }
    }
    items.extend([(0, ""), (6, "退出 CodeSearch")]);
    match shell::popup(hwnd, anchor, &items)? {
        1 => show(hwnd),
        n @ (2 | 3) => {
            show(hwnd);
            pick(hwnd, n == 3)?;
        }
        4 => submit(Change::Rebuild)?,
        5 => submit(Change::Stop)?,
        // SAFETY: called only on the owning thread, with no state borrowed.
        6 => unsafe { DestroyWindow(hwnd)?; },
        _ => {}
    }
    Ok(())
}

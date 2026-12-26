use super::*;
use std::collections::BTreeMap;
type Map = BTreeMap<String, String>;
fn read(path: &std::path::Path) -> R<Map> {
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| "备注文件格式异常，已停止写入".into())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(_) => Err("无法读取备注文件".into()),
    }
}
fn write(path: &std::path::Path, id: &str, note: &str) -> R<Map> {
    let mut rows = read(path)?;
    if note.trim().is_empty() {
        rows.remove(id);
    } else {
        rows.insert(id.into(), note.trim().into());
    }
    vault::atomic(
        path,
        &serde_json::to_vec(&rows).map_err(|_| "备注保存失败")?,
    )?;
    Ok(rows)
}
struct Edit {
    id: String,
    email: String,
    draft: String,
    focus: bool,
    error: String,
}
pub struct Notes {
    rows: R<Map>,
    edit: Option<Edit>,
}
impl Notes {
    pub fn load() -> Self {
        Self {
            rows: read(&dir().join("notes.json")),
            edit: None,
        }
    }
    fn save(&mut self, id: &str, note: &str) -> R<()> {
        let _guard = vault::Lock::acquire()?;
        self.rows = Ok(write(&dir().join("notes.json"), id, note)?);
        Ok(())
    }
    pub fn remove(&mut self, id: &str) -> R<()> {
        if dir().join("notes.json").exists() {
            self.save(id, "")?;
        }
        Ok(())
    }
    pub fn row(&mut self, ui: &mut Ui, p: &Painter, offset: Vec2, id: &str, email: &str, y: f32) {
        let r = rect(510., y - 15., 143., 30.);
        let resp = ui
            .interact(r.translate(offset), Id::new(("note", id)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let note = self.rows.as_ref().ok().and_then(|m| m.get(id));
        let label = if self.rows.is_err() {
            "备注读取失败"
        } else {
            note.map(String::as_str).unwrap_or("＋ 备注")
        };
        let hover = resp.hovered();
        p.rect_filled(r, 7, col(if hover { 0x32333f } else { 0x1e1f27 }));
        let color = col(if hover {
            0xffffff
        } else if note.is_some() {
            0xc9cafa
        } else {
            0xaaaab6
        });
        let mut short = label.to_owned();
        if p.layout_no_wrap(short.clone(), font(12., false), color)
            .size()
            .x
            > 123.
        {
            short = label.chars().take(9).collect();
            short.push('…');
        }
        p.with_clip_rect(r).text(
            r.center(),
            Align2::CENTER_CENTER,
            short,
            font(12., false),
            color,
        );
        if resp.clicked() {
            self.edit = Some(Edit {
                id: id.into(),
                email: email.into(),
                draft: note.cloned().unwrap_or_default(),
                focus: true,
                error: self.rows.as_ref().err().cloned().unwrap_or_default(),
            });
        }
        if let Some(note) = note {
            resp.on_hover_text(
                RichText::new(format!("{note}\n点击编辑备注")).font(font(12., false)),
            );
        }
    }
    pub fn dialog(&mut self, ctx: &Context) {
        let Some(mut edit) = self.edit.take() else {
            return;
        };
        let mut save = false;
        let mut cancel = false;
        let modal = Modal::new(Id::new("notes-editor"))
            .frame(
                Frame::NONE
                    .fill(col(0x1d1e24))
                    .inner_margin(24)
                    .corner_radius(14),
            )
            .show(ctx, |ui| {
                ui.set_width(410.);
                *ui.visuals_mut() = Visuals::dark();
                ui.visuals_mut().override_text_color = Some(col(0xf2f2f6));
                ui.label(RichText::new("账号备注").font(font(18., true)));
                ui.add_space(6.);
                ui.label(RichText::new(&edit.email).font(font(13., false)));
                ui.add_space(16.);
                let input = ui.add(
                    TextEdit::singleline(&mut edit.draft)
                        .font(font(14., false))
                        .desired_width(400.)
                        .margin(vec2(9., 8.))
                        .char_limit(120),
                );
                if edit.focus {
                    input.request_focus();
                    edit.focus = false;
                }
                save = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                ui.add_space(6.);
                ui.label(
                    RichText::new(format!(
                        "仅保存在本机，留空保存可清除备注     {}/120",
                        edit.draft.chars().count()
                    ))
                    .font(font(12., false))
                    .color(col(0xaaaab6)),
                );
                if !edit.error.is_empty() {
                    ui.label(
                        RichText::new(&edit.error)
                            .font(font(12., false))
                            .color(col(0xffaaaa)),
                    );
                }
                ui.add_space(14.);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let button = |s: &str| {
                        Button::new(RichText::new(s).font(font(13., false)))
                            .min_size(vec2(76., 32.))
                            .corner_radius(7)
                    };
                    save |= ui.add(button("保存").fill(col(0x545883))).clicked();
                    cancel = ui.add(button("取消")).clicked();
                });
            });
        if save {
            match self.save(&edit.id, &edit.draft) {
                Ok(()) => return,
                Err(e) => edit.error = e,
            }
        }
        if !cancel && !modal.should_close() {
            self.edit = Some(edit);
        }
    }
}
#[test]
fn notes_round_trip_and_preserve_other_accounts() {
    let path = env::temp_dir().join(format!("notes-test-{}.json", std::process::id()));
    write(&path, "one", "  项目甲  ").unwrap();
    write(&path, "two", "项目乙").unwrap();
    assert_eq!(read(&path).unwrap()["one"], "项目甲");
    write(&path, "one", " ").unwrap();
    assert_eq!(
        read(&path).unwrap(),
        Map::from([("two".into(), "项目乙".into())])
    );
    fs::write(&path, b"broken").unwrap();
    assert!(write(&path, "one", "oops").is_err());
    assert_eq!(fs::read(&path).unwrap(), b"broken");
    fs::remove_file(path).unwrap();
}

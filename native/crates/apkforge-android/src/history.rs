use super::{ForgeApp, design, egui};
use apkforge_core::{ChangeKind, FileDiff};

#[derive(Default)]
pub(super) struct History {
    name: String,
    selected: Option<(String, Vec<FileDiff>)>,
    delete: Option<String>,
}

pub(super) fn date(timestamp: u64) -> String {
    match time::OffsetDateTime::from_unix_timestamp((timestamp / 1000) as i64) {
        Ok(t) => format!(
            "{:02}.{:02}.{}  {:02}:{:02} UTC",
            t.day(),
            t.month() as u8,
            t.year(),
            t.hour(),
            t.minute()
        ),
        Err(_) => "Дата неизвестна".into(),
    }
}

pub(super) fn quantity(n: u64, forms: [&str; 3]) -> String {
    let idx = match (n % 100, n % 10) {
        (11..=14, _) => 2,
        (_, 1) => 0,
        (_, 2..=4) => 1,
        _ => 2,
    };
    format!("{n} {}", forms[idx])
}

pub(super) fn diffs(ui: &mut egui::Ui, changes: &[FileDiff]) {
    if changes.is_empty() {
        design::hint(ui, "В сохранённых файлах нет изменений.");
    }
    for diff in changes {
        let mark = match diff.kind {
            ChangeKind::Added => "+",
            ChangeKind::Removed => "−",
            ChangeKind::Modified => "~",
        };
        ui.collapsing(format!("{mark} {}", diff.path), |ui| {
            ui.small(format!(
                "Было {} байт, стало {}",
                diff.old_size, diff.new_size
            ));
            for line in diff.preview.lines() {
                let color = match line.chars().next() {
                    Some('+') => egui::Color32::from_rgb(115, 223, 173),
                    Some('-') => egui::Color32::from_rgb(252, 155, 151),
                    _ => design::MUTED,
                };
                ui.label(egui::RichText::new(line).size(12.).monospace().color(color));
            }
        });
    }
}

impl ForgeApp {
    pub(super) fn native_history(&mut self, ui: &mut egui::Ui) {
        let (Some(store), Some(project)) = (self.store.clone(), self.project.clone()) else {
            return;
        };
        let id = &project.id;
        design::section(ui, &project.name);
        design::hint(
            ui,
            "Снимок хранит файлы проекта. Восстановление создаст копию с отдельной подписью.",
        );
        super::system_input::line(
            ui,
            &mut self.history.name,
            "Название снимка",
            "Название снимка",
            120,
        );
        if design::action(ui, "Создать снимок", true).clicked() {
            if self.dirty {
                self.status = "Сначала сохрани файл.".into();
            } else {
                let label = match self.history.name.trim() {
                    "" => "Резервная версия",
                    text => text,
                };
                match store.snapshot_native(id, label) {
                    Ok(_) => {
                        self.history.name.clear();
                        self.status = "Снимок сохранён".into();
                    }
                    Err(e) => self.status = format!("Ошибка снимка. {e}"),
                }
            }
        }
        let snapshots = match store.native_snapshots(id) {
            Ok(list) => list,
            Err(e) => {
                ui.colored_label(egui::Color32::LIGHT_RED, format!("Ошибка истории. {e}"));
                return;
            }
        };
        if snapshots.is_empty() {
            design::hint(ui, "Снимков ещё нет.");
        } else {
            ui.small(format!("Снимков {} из 30", snapshots.len()));
        }
        for snap in snapshots.into_iter().rev() {
            ui.push_id(&snap.id, |ui| {
                design::card().show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.strong(&snap.label);
                    ui.small(format!(
                        "{} · {} · {} КБ",
                        date(snap.timestamp),
                        quantity(snap.file_count as u64, ["файл", "файла", "файлов"]),
                        snap.bytes.div_ceil(1024)
                    ));
                    if snap.sha256.is_none() {
                        ui.small("Старый снимок без контрольной суммы");
                    }
                    let expanded = self
                        .history
                        .selected
                        .as_ref()
                        .is_some_and(|(v, _)| v == &snap.id);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .button(if expanded {
                                "Скрыть"
                            } else {
                                "Сравнить"
                            })
                            .clicked()
                        {
                            if expanded {
                                self.history.selected = None;
                            } else {
                                match store.diff_snapshot(id, &snap.id) {
                                    Ok(changes) => {
                                        self.history.selected = Some((snap.id.clone(), changes))
                                    }
                                    Err(e) => self.status = format!("Не удалось сравнить. {e}"),
                                }
                            }
                        }
                        if ui.button("Восстановить копию").clicked() {
                            if self.dirty {
                                self.status = "Сначала сохрани текущий файл.".into();
                            } else {
                                match store.restore_native_snapshot_as_copy(id, &snap.id) {
                                    Ok(copy) => self.open_project(copy),
                                    Err(e) => self.status = format!("Ошибка восстановления. {e}"),
                                }
                            }
                        }
                        if ui.button("Удалить").clicked() {
                            self.history.delete = Some(snap.id.clone());
                        }
                    });
                    if self.history.delete.as_deref() == Some(&snap.id) {
                        ui.label("Удалить этот снимок навсегда?");
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Оставить").clicked() {
                                self.history.delete = None;
                            }
                            if ui.button("Да, удалить").clicked() {
                                match store.delete_snapshot(id, &snap.id) {
                                    Ok(()) => {
                                        self.history.delete = None;
                                        self.history.selected = None;
                                        self.status = "Снимок удалён".into();
                                    }
                                    Err(e) => self.status = format!("Снимок сохранён. {e}"),
                                }
                            }
                        });
                    }
                    if let Some((selected, changes)) = &self.history.selected
                        && selected == &snap.id
                    {
                        design::hint(ui, "Изменения с момента снимка");
                        diffs(ui, changes);
                    }
                })
            });
            if self.project.as_ref().is_none_or(|p| p.id != *id) {
                break;
            }
        }
    }
}

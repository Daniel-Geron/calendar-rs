//! Files: choosing one, adding them to an event (they go to the user's Google Drive), and dropping
//! them onto the window.

use crate::api::NO_CONNECTION;
use crate::app::{App, Modal, Msg, Undo, small_icon};
use crate::auth;
use crate::bidi;
use crate::editor::Editor;
use crate::ics::{self, Parsed};
use crate::model::Attachment;
use crate::theme::{font, icon};
use egui::{self, Align2, Button, CornerRadius, Id, LayerId, Order, RichText, Stroke, StrokeKind, vec2};
use std::path::{Path, PathBuf};

/// Google allows this many for an event.
pub const MOST: usize = 25;

const NEEDS_DRIVE: &str = "Files go to your Google Drive, so this needs a Google account.";

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Asks for a file in the background, with the standard Windows dialog. `then` gets what was chosen.
/// `filter`: pairs of "name\0pattern\0", ending with an extra "\0".
pub fn ask(title: &'static str, filter: &'static str, then: impl FnOnce(Option<PathBuf>) + Send + 'static) {
    let owner = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as isize;
    crate::config::in_background(move || then(pick(owner, title, filter)));
}

fn pick(owner: isize, title: &str, filter: &str) -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 4096];
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner as _;
        ofn.lpstrFile = buf.as_mut_ptr();
        ofn.nMaxFile = buf.len() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_EXPLORER | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut ofn) == 0 {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Everything in these calendar files, and what to call them.
fn read_ics(files: &[PathBuf]) -> Result<(String, Parsed), String> {
    let mut all = Parsed { items: vec![], skipped: 0 };
    for f in files {
        let p = ics::parse(&std::fs::read(f).map_err(|e| format!("Couldn't read {}: {e}", name(f)))?);
        all.items.extend(p.items);
        all.skipped += p.skipped;
    }
    Ok((if let [f] = files { name(f) } else { format!("{} files", files.len()) }, all))
}

/// What becomes of files that are dropped on the window.
enum Dropped {
    Attach,
    Import,
}

impl App {
    /// Asks for an .ics file; what's in it comes back as [`Msg::IcsPicked`].
    pub fn start_import(&mut self) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        ask("Import events", "Calendar files (*.ics)\0*.ics;*.ical;*.ifb\0All files\0*.*\0\0", move |f| {
            if let Some(f) = f {
                let _ = tx.send(Msg::IcsPicked(read_ics(&[f])));
                ctx.request_repaint();
            }
        });
    }

    // ------------------------------------------------------------------ attachments

    /// Asks for a file to add to the event that's open.
    pub fn attach_file(&mut self) {
        if self.api.is_none() {
            return self.notify(NEEDS_DRIVE.into());
        }
        let Some(ed) = self.editor.as_mut() else { return };
        ed.picking = true;
        let (editor, tx, ctx) = (ed.uid, self.tx.clone(), self.ctx.clone());
        let filter = "All files\0*.*\0Documents\0*.pdf;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.txt\0Images\0*.png;*.jpg;*.jpeg;*.gif;*.webp\0\0";
        ask("Attach a file", filter, move |f| {
            let _ = tx.send(Msg::FilePicked { editor, file: f });
            ctx.request_repaint();
        });
    }

    /// The events that are being edited (closed meanwhile, they can still be opened again).
    fn drafts(&mut self) -> impl Iterator<Item = &mut Editor> {
        let closed = self.undos.iter_mut().filter_map(|(u, _)| if let Undo::Discard(e, _) = u { Some(&mut **e) } else { None });
        self.editor.iter_mut().chain(closed)
    }

    fn draft(&mut self, uid: u64) -> Option<&mut Editor> {
        self.drafts().find(|e| e.uid == uid)
    }

    pub fn on_file_picked(&mut self, editor: u64, file: Option<PathBuf>) {
        if let Some(ed) = self.draft(editor) {
            ed.picking = false;
            self.attach(editor, file.into_iter().collect());
        }
    }

    fn attach(&mut self, editor: u64, files: Vec<PathBuf>) {
        let Some(ed) = self.draft(editor) else { return };
        let idle = ed.uploads.is_empty();
        ed.uploads.extend(files);
        if idle {
            self.upload_next(editor);
        }
    }

    /// They go one after the other, and wait while nobody is signed in.
    fn upload_next(&mut self, editor: u64) {
        let nobody = self.api.is_none();
        let Some(ed) = self.draft(editor) else { return };
        ed.uploads_wait = nobody;
        let Some(file) = ed.uploads.front().filter(|_| !nobody).cloned() else { return };
        self.spawn(move |api| {
            let result = api.upload_to_drive(&file);
            Msg::Uploaded { editor, file, result }
        });
    }

    /// The files that waited for a sign-in can go on.
    pub fn upload_again(&mut self) {
        let waiting: Vec<u64> = self.drafts().filter(|ed| ed.uploads_wait).map(|ed| ed.uid).collect();
        waiting.into_iter().for_each(|uid| self.upload_next(uid));
    }

    pub fn on_uploaded(&mut self, editor: u64, file: PathBuf, result: Result<Attachment, String>) {
        let Some(ed) = self.draft(editor).filter(|ed| ed.uploads.front() == Some(&file)) else { return }; // (not wanted any more)
        if result.as_ref().is_err_and(|e| e == auth::REAUTH) {
            ed.uploads_wait = true;
            return self.on_error(auth::REAUTH.into());
        }
        ed.uploads.pop_front();
        match result {
            Ok(a) => ed.attachments.push(a),
            Err(e) if e.starts_with(NO_CONNECTION) => self.notify("Couldn't add the file: no internet connection.".into()),
            Err(e) => {
                self.needs_permission(&e, "Couldn't add the file");
                self.on_error(e);
            }
        }
        self.upload_next(editor);
    }

    pub fn attachments_ui(&mut self, ui: &mut egui::Ui, ed: &mut Editor) {
        let pal = self.pal;
        ui.horizontal_top(|ui| {
            ui.add_sized([24.0, 30.0], egui::Label::new(RichText::new(icon::ATTACH).size(16.0).color(pal.dim)));
            ui.vertical(|ui| {
                let mut remove = None;
                for (i, a) in ed.attachments.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.link(bidi::one_line(ui, &bidi::file_name(&a.title), 380.0)).on_hover_text("Open").clicked() && !a.url.is_empty() {
                            let _ = crate::model::open_web(&a.url);
                        }
                        if small_icon(ui, icon::CLOSE, "Remove attachment").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    ed.attachments.remove(i);
                }
                ui.horizontal(|ui| {
                    // the file dialog is opened from App, which needs the editor back in place
                    let b = Button::new("Add attachment").corner_radius(CornerRadius::same(16));
                    let tip = "Uploads a file to your Google Drive. You can also drop files here.";
                    if ui.add_enabled(!ed.picking && ed.uploads.is_empty(), b).on_hover_text(tip).clicked() {
                        ed.want_attach = true;
                    }
                    if let Some(f) = ed.uploads.front() {
                        ui.add(egui::Spinner::new().size(14.0));
                        let more = match ed.uploads.len() - 1 {
                            0 => String::new(),
                            n => format!(" and {n} more"),
                        };
                        bidi::label(ui, &format!("Uploading {}{more}…", bidi::file_name(&name(f))), font(12.5), pal.dim, 260.0, 1);
                        if small_icon(ui, icon::CLOSE, "Stop").clicked() {
                            ed.uploads.clear();
                        }
                    }
                });
            });
        });
    }

    // ------------------------------------------------------------------ dropping files

    fn drop_does(&self, files: &[PathBuf]) -> Result<Dropped, &'static str> {
        let events = |f: &PathBuf| f.extension().is_some_and(|e| ["ics", "ical", "ifb"].iter().any(|x| e.eq_ignore_ascii_case(x)));
        match &self.editor {
            Some(ed) if ed.task => Err("Google Tasks can't keep files."),
            Some(ed) if ed.birthday => Err("Google can't keep files with a birthday."),
            Some(_) if self.api.is_none() => Err(NEEDS_DRIVE),
            Some(_) => Ok(Dropped::Attach),
            None if self.quick.is_some() => Err("Choose More options first to add files to this event."),
            None if !files.iter().all(events) => Err("Open an event to add files to it, or drop an .ics file here to import its events."),
            // (something may be typed in there)
            None if self.scope.is_some() || !matches!(self.modal, None | Some(Modal::Settings | Modal::Help | Modal::Holidays | Modal::Import { .. })) => {
                Err("Close what's open here first to import events.")
            }
            None => Ok(Dropped::Import),
        }
    }

    /// Files that are dragged over the window, or dropped onto it.
    pub fn drops_ui(&mut self, ctx: &egui::Context) {
        let (over, mut dropped): (Vec<PathBuf>, Vec<PathBuf>) = ctx.input(|i| {
            let over = i.raw.hovered_files.iter().filter_map(|f| f.path.clone()).collect();
            (over, i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect())
        });
        if !dropped.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            match self.drop_does(&dropped) {
                Err(why) => self.notify(why.into()),
                Ok(Dropped::Attach) => {
                    dropped.retain(|f| f.is_file());
                    if dropped.is_empty() {
                        self.notify("Folders can't be added to an event.".into());
                    } else if let Some(uid) = self.editor.as_ref().map(|e| e.uid) {
                        self.attach(uid, dropped);
                    }
                }
                Ok(Dropped::Import) => {
                    (self.popup, self.day_list) = (None, None);
                    let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                    crate::config::in_background(move || {
                        let _ = tx.send(Msg::IcsPicked(read_ics(&dropped)));
                        ctx.request_repaint();
                    });
                }
            }
        }
        if over.is_empty() {
            return;
        }
        let pal = self.pal;
        let (text, color) = match self.drop_does(&over) {
            Ok(Dropped::Attach) if over.len() > 1 => ("Drop to add them to this event", pal.accent),
            Ok(Dropped::Attach) => ("Drop to add it to this event", pal.accent),
            Ok(Dropped::Import) => ("Drop to import the events", pal.accent),
            Err(why) => (why, pal.dim),
        };
        let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::unique("drop")));
        let r = ctx.content_rect();
        p.rect_filled(r, 0, pal.bg.gamma_multiply(0.9));
        p.rect_stroke(r.shrink(12.0), 14, Stroke::new(2.0, color), StrokeKind::Inside);
        p.text(r.center() - vec2(0.0, 34.0), Align2::CENTER_CENTER, icon::ATTACH, font(34.0), color);
        let g = p.layout(text.into(), font(18.0), color, r.width() - 80.0);
        p.galley(r.center() + vec2(-g.size().x / 2.0, 6.0), g, color);
    }
}

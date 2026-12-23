//! Pure-Rust interactive archival scan crop modal for JPG/JPEG/PNG uploads.
//! Runs identical `akshar_types::detect_document_crop_rgba` detection in both
//! native-server and static browser Wasm builds (zero extra crate dependencies).

use crate::a11y;
use crate::api;
use akshar_types::{AutoCropMode, CropRect, detect_document_crop_rgba};
use leptos::prelude::*;
use leptos::task::spawn_local;
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;
use web_sys::{CanvasRenderingContext2d, HtmlCanvasElement, HtmlImageElement, Url};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Draw,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Move,
}

#[derive(Debug, Clone, Copy)]
struct DragState {
    kind: DragKind,
    anchor_x: f32,
    anchor_y: f32,
    orig: CropRect,
}

/// Interactive crop & rotate modal shown when a user uploads a JPG/JPEG/PNG scan.
#[component]
pub fn ImageCropModal(
    file: web_sys::File,
    domain_tag: String,
    on_cancel: Callback<()>,
    on_imported: Callback<akshar_types::DocumentSummary>,
    toast: RwSignal<Option<String>>,
) -> impl IntoView {
    let filename = {
        let n = file.name();
        if n.trim().is_empty() {
            "scan.jpg".to_string()
        } else {
            n
        }
    };
    let filename_sv = StoredValue::new(filename.clone());
    let domain_sv = StoredValue::new(domain_tag);

    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();
    let img_holder: StoredValue<Option<HtmlImageElement>, LocalStorage> =
        StoredValue::new_local(None);
    let obj_url_holder: StoredValue<Option<String>, LocalStorage> = StoredValue::new_local(None);

    let ready = RwSignal::new(false);
    let load_error = RwSignal::new(Option::<String>::None);
    let exporting = RwSignal::new(false);
    let rot_quarters = RwSignal::new(0u8);
    let crop = RwSignal::new(CropRect::FULL);
    let active_mode = RwSignal::new(AutoCropMode::Sheet);
    let img_dims = RwSignal::new((0u32, 0u32)); // rotated pixel dimensions
    let drag_state: StoredValue<Option<DragState>, LocalStorage> = StoredValue::new_local(None);

    #[cfg(feature = "image-preprocess")]
    let opt_deskew = RwSignal::new(false);
    #[cfg(feature = "image-preprocess")]
    let opt_suppress_stamps = RwSignal::new(false);
    #[cfg(feature = "image-preprocess")]
    let opt_sauvola = RwSignal::new(false);
    #[cfg(feature = "image-preprocess")]
    let opt_line_boxes = RwSignal::new(false);
    #[cfg(feature = "image-preprocess")]
    let deskew_deg_label = RwSignal::new(0.0f32);

    // Helper: draw the rotated image into an offscreen canvas sized to `(out_w, out_h)`.
    let render_rotated_to_canvas =
        move |img: &HtmlImageElement, rot: u8, max_side: u32| -> Option<(HtmlCanvasElement, u32, u32)> {
            let nat_w = img.natural_width();
            let nat_h = img.natural_height();
            if nat_w == 0 || nat_h == 0 {
                return None;
            }
            let (rw, rh) = if rot % 2 == 1 {
                (nat_h, nat_w)
            } else {
                (nat_w, nat_h)
            };
            let scale = if rw.max(rh) > max_side {
                max_side as f64 / rw.max(rh) as f64
            } else {
                1.0
            };
            let out_w = ((rw as f64 * scale).round() as u32).max(1);
            let out_h = ((rh as f64 * scale).round() as u32).max(1);
            let doc = web_sys::window()?.document()?;
            let el = doc.create_element("canvas").ok()?;
            let canvas: HtmlCanvasElement = el.dyn_into().ok()?;
            canvas.set_width(out_w);
            canvas.set_height(out_h);
            let ctx: CanvasRenderingContext2d = canvas
                .get_context("2d")
                .ok()??
                .dyn_into()
                .ok()?;
            ctx.save();
            match rot % 4 {
                1 => {
                    let _ = ctx.translate(out_w as f64, 0.0);
                    let _ = ctx.rotate(std::f64::consts::FRAC_PI_2);
                    let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(
                        img,
                        0.0,
                        0.0,
                        out_h as f64,
                        out_w as f64,
                    );
                }
                2 => {
                    let _ = ctx.translate(out_w as f64, out_h as f64);
                    let _ = ctx.rotate(std::f64::consts::PI);
                    let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(
                        img,
                        0.0,
                        0.0,
                        out_w as f64,
                        out_h as f64,
                    );
                }
                3 => {
                    let _ = ctx.translate(0.0, out_h as f64);
                    let _ = ctx.rotate(-std::f64::consts::FRAC_PI_2);
                    let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(
                        img,
                        0.0,
                        0.0,
                        out_h as f64,
                        out_w as f64,
                    );
                }
                _ => {
                    let _ = ctx.draw_image_with_html_image_element_and_dw_and_dh(
                        img,
                        0.0,
                        0.0,
                        out_w as f64,
                        out_h as f64,
                    );
                }
            }
            ctx.restore();
            Some((canvas, rw, rh))
        };

    // Run pure-Rust auto-crop detection via a compact 360px analysis canvas.
    let run_autocrop = move |mode: AutoCropMode, rot: u8| {
        active_mode.set(mode);
        let Some(img) = img_holder.get_value() else {
            return;
        };
        let Some((ana, rw, rh)) = render_rotated_to_canvas(&img, rot, 360) else {
            return;
        };
        img_dims.set((rw, rh));
        if mode == AutoCropMode::Full {
            crop.set(CropRect::FULL);
            return;
        }
        let Ok(Some(ctx_val)) = ana.get_context("2d") else {
            return;
        };
        let Ok(ctx) = ctx_val.dyn_into::<CanvasRenderingContext2d>() else {
            return;
        };
        let Ok(data) = ctx.get_image_data(0.0, 0.0, ana.width() as f64, ana.height() as f64) else {
            return;
        };
        let raw = data.data();
        let rect = detect_document_crop_rgba(
            raw.0.as_slice(),
            ana.width() as usize,
            ana.height() as usize,
            mode,
        );
        crop.set(rect);
    };

    // Load uploaded file into an HtmlImageElement using a Blob object URL (handles EXIF natively).
    let file_for_load = file.clone();
    Effect::new(move |_| {
        if obj_url_holder.get_value().is_some() {
            return;
        }
        let Ok(url) = Url::create_object_url_with_blob(&file_for_load) else {
            load_error.set(Some("Failed to create browser preview URL for image.".to_string()));
            return;
        };
        obj_url_holder.set_value(Some(url.clone()));

        let Ok(img) = HtmlImageElement::new() else {
            load_error.set(Some("Browser image decoder unavailable.".to_string()));
            return;
        };
        let img_clone = img.clone();
        let on_load = Closure::once(Box::new(move || {
            img_holder.set_value(Some(img_clone));
            ready.set(true);
            run_autocrop(AutoCropMode::Sheet, 0);
        }) as Box<dyn FnOnce()>);
        let on_err = Closure::once(Box::new(move || {
            load_error.set(Some("Could not decode image file. Please try a valid JPG or PNG.".to_string()));
        }) as Box<dyn FnOnce()>);
        img.set_onload(Some(on_load.as_ref().unchecked_ref()));
        img.set_onerror(Some(on_err.as_ref().unchecked_ref()));
        on_load.forget();
        on_err.forget();
        img.set_src(&url);
    });

    on_cleanup(move || {
        if let Some(url) = obj_url_holder.get_value() {
            let _ = Url::revoke_object_url(&url);
        }
    });

    // Redraw preview canvas whenever ready, rotation, or crop rectangle changes.
    Effect::new(move |_| {
        let is_ready = ready.get();
        let rot = rot_quarters.get();
        let rect = crop.get();
        #[cfg(feature = "image-preprocess")]
        let (do_deskew, do_stamps, do_sauvola, do_lines) = (
            opt_deskew.get(),
            opt_suppress_stamps.get(),
            opt_sauvola.get(),
            opt_line_boxes.get(),
        );
        if !is_ready {
            return;
        }
        let Some(display) = canvas_ref.get() else {
            return;
        };
        let Some(img) = img_holder.get_value() else {
            return;
        };
        let Some((src_canvas, _, _)) = render_rotated_to_canvas(&img, rot, 1200) else {
            return;
        };
        let w = src_canvas.width();
        let h = src_canvas.height();
        display.set_width(w);
        display.set_height(h);
        let Ok(Some(ctx_val)) = display.get_context("2d") else {
            return;
        };
        let Ok(ctx) = ctx_val.dyn_into::<CanvasRenderingContext2d>() else {
            return;
        };
        ctx.clear_rect(0.0, 0.0, w as f64, h as f64);
        let _ = ctx.draw_image_with_html_canvas_element(&src_canvas, 0.0, 0.0);

        #[cfg(feature = "image-preprocess")]
        if (do_deskew || do_stamps || do_sauvola || do_lines)
            && let Ok(img_data) = ctx.get_image_data(0.0, 0.0, w as f64, h as f64)
        {
            let mut buf = img_data.data().0;
            if do_stamps {
                buf = akshar_types::suppress_stamps_rgba(&buf, w as usize, h as usize);
            }
            if do_deskew {
                let deg = akshar_types::estimate_deskew_angle_rgba(&buf, w as usize, h as usize, 12.0);
                deskew_deg_label.set(deg);
                if deg.abs() >= 0.15 {
                    buf = akshar_types::rotate_rgba_bilinear(&buf, w as usize, h as usize, deg);
                }
            } else {
                deskew_deg_label.set(0.0);
            }
            if do_sauvola {
                let rad = (w.min(h) as usize / 36).clamp(8, 22);
                buf = akshar_types::sauvola_binarize_rgba(&buf, w as usize, h as usize, rad, 0.22);
            }
            if (do_deskew || do_stamps || do_sauvola)
                && let Ok(out_img) = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
                    wasm_bindgen::Clamped(&buf),
                    w,
                    h,
                )
            {
                let _ = ctx.put_image_data(&out_img, 0.0, 0.0);
            }
            if do_lines {
                let lines = akshar_types::detect_text_line_bboxes_rgba(&buf, w as usize, h as usize);
                ctx.set_stroke_style_str("rgba(16, 185, 129, 0.85)");
                ctx.set_line_width((w.max(h) as f64 / 520.0).max(1.25));
                for l in lines {
                    ctx.stroke_rect(
                        (l.x0 * w as f32) as f64,
                        (l.y0 * h as f32) as f64,
                        (l.width() * w as f32) as f64,
                        (l.height() * h as f32) as f64,
                    );
                }
            }
        }

        let rx = (rect.x0 * w as f32) as f64;
        let ry = (rect.y0 * h as f32) as f64;
        let rw = (rect.width() * w as f32) as f64;
        let rh = (rect.height() * h as f32) as f64;

        // Dim excluded margins (scanner mat, rulers, calibration targets)
        ctx.set_fill_style_str("rgba(15, 23, 42, 0.56)");
        ctx.fill_rect(0.0, 0.0, w as f64, ry);
        ctx.fill_rect(0.0, ry + rh, w as f64, (h as f64) - (ry + rh));
        ctx.fill_rect(0.0, ry, rx, rh);
        ctx.fill_rect(rx + rw, ry, (w as f64) - (rx + rw), rh);

        // Crisp crop border & subtle thirds guide
        ctx.set_stroke_style_str("#ef4444");
        ctx.set_line_width((w.max(h) as f64 / 360.0).max(2.0));
        ctx.stroke_rect(rx, ry, rw, rh);

        ctx.set_stroke_style_str("rgba(255, 255, 255, 0.45)");
        ctx.set_line_width(1.0);
        for k in [1.0 / 3.0, 2.0 / 3.0] {
            ctx.begin_path();
            ctx.move_to(rx + rw * k, ry);
            ctx.line_to(rx + rw * k, ry + rh);
            ctx.move_to(rx, ry + rh * k);
            ctx.line_to(rx + rw, ry + rh * k);
            ctx.stroke();
        }

        // Draggable corner handles
        let hs = (w.max(h) as f64 * 0.022).clamp(10.0, 22.0);
        ctx.set_fill_style_str("#ffffff");
        ctx.set_stroke_style_str("#b91c1c");
        ctx.set_line_width(2.5);
        for (hx, hy) in [
            (rx, ry),
            (rx + rw, ry),
            (rx, ry + rh),
            (rx + rw, ry + rh),
        ] {
            ctx.fill_rect(hx - hs * 0.5, hy - hs * 0.5, hs, hs);
            ctx.stroke_rect(hx - hs * 0.5, hy - hs * 0.5, hs, hs);
        }
    });

    let pointer_norm = move |ev: &web_sys::PointerEvent| -> Option<(f32, f32)> {
        let canvas = canvas_ref.get()?;
        let r = canvas.get_bounding_client_rect();
        if r.width() <= 0.0 || r.height() <= 0.0 {
            return None;
        }
        let x = ((ev.client_x() as f64 - r.left()) / r.width()).clamp(0.0, 1.0) as f32;
        let y = ((ev.client_y() as f64 - r.top()) / r.height()).clamp(0.0, 1.0) as f32;
        Some((x, y))
    };

    let on_pointer_down = move |ev: web_sys::PointerEvent| {
        if !ready.get_untracked() || exporting.get_untracked() {
            return;
        }
        let Some((x, y)) = pointer_norm(&ev) else {
            return;
        };
        if let Some(c) = canvas_ref.get() {
            let _ = c.set_pointer_capture(ev.pointer_id());
        }
        let cur = crop.get_untracked();
        let tol = 0.055;
        let kind = if (x - cur.x0).abs() < tol && (y - cur.y0).abs() < tol {
            DragKind::TopLeft
        } else if (x - cur.x1).abs() < tol && (y - cur.y0).abs() < tol {
            DragKind::TopRight
        } else if (x - cur.x0).abs() < tol && (y - cur.y1).abs() < tol {
            DragKind::BottomLeft
        } else if (x - cur.x1).abs() < tol && (y - cur.y1).abs() < tol {
            DragKind::BottomRight
        } else if x > cur.x0 && x < cur.x1 && y > cur.y0 && y < cur.y1 {
            DragKind::Move
        } else {
            DragKind::Draw
        };
        drag_state.set_value(Some(DragState {
            kind,
            anchor_x: x,
            anchor_y: y,
            orig: cur,
        }));
    };

    let on_pointer_move = move |ev: web_sys::PointerEvent| {
        let Some(ds) = drag_state.get_value() else {
            return;
        };
        let Some((x, y)) = pointer_norm(&ev) else {
            return;
        };
        let next = match ds.kind {
            DragKind::TopLeft => CropRect::clamped(x, y, ds.orig.x1, ds.orig.y1),
            DragKind::TopRight => CropRect::clamped(ds.orig.x0, y, x, ds.orig.y1),
            DragKind::BottomLeft => CropRect::clamped(x, ds.orig.y0, ds.orig.x1, y),
            DragKind::BottomRight => CropRect::clamped(ds.orig.x0, ds.orig.y0, x, y),
            DragKind::Move => {
                let w = ds.orig.width();
                let h = ds.orig.height();
                let dx = x - ds.anchor_x;
                let dy = y - ds.anchor_y;
                let nx0 = (ds.orig.x0 + dx).clamp(0.0, (1.0 - w).max(0.0));
                let ny0 = (ds.orig.y0 + dy).clamp(0.0, (1.0 - h).max(0.0));
                CropRect::clamped(nx0, ny0, nx0 + w, ny0 + h)
            }
            DragKind::Draw => CropRect::clamped(ds.anchor_x, ds.anchor_y, x, y),
        };
        crop.set(next);
    };

    let end_drag = move |_| {
        drag_state.set_value(None);
    };

    let on_confirm = move |_| {
        if exporting.get_untracked() || !ready.get_untracked() {
            return;
        }
        let Some(img) = img_holder.get_value() else {
            return;
        };
        let rot = rot_quarters.get_untracked();
        let rect = crop.get_untracked();
        let Some((full_rot, rw, rh)) = render_rotated_to_canvas(&img, rot, 3200) else {
            toast.set(Some("Failed to render rotated image.".to_string()));
            return;
        };
        let _ = (rw, rh);
        let (px, py, pw, ph) = rect.to_pixels(full_rot.width(), full_rot.height());
        let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
            return;
        };
        let Ok(out_el) = doc.create_element("canvas") else {
            return;
        };
        let Ok(out_canvas) = out_el.dyn_into::<HtmlCanvasElement>() else {
            return;
        };
        out_canvas.set_width(pw);
        out_canvas.set_height(ph);
        let Ok(Some(ctx_val)) = out_canvas.get_context("2d") else {
            return;
        };
        let Ok(ctx) = ctx_val.dyn_into::<CanvasRenderingContext2d>() else {
            return;
        };
        ctx.set_fill_style_str("#ffffff");
        ctx.fill_rect(0.0, 0.0, pw as f64, ph as f64);
        if ctx
            .draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                &full_rot,
                px as f64,
                py as f64,
                pw as f64,
                ph as f64,
                0.0,
                0.0,
                pw as f64,
                ph as f64,
            )
            .is_err()
        {
            toast.set(Some("Failed to slice cropped region.".to_string()));
            return;
        }

        #[cfg(feature = "image-preprocess")]
        {
            // Keep the saved archival copy FULL-COLOR so colored headings, red dates, and seals
            // are NEVER erased from the stored document! When `Mute Stamps` or `OCR B&W` is
            // enabled, those color-destructive filters apply only to the preview and the separate
            // downloadable OCR derivative — never to the imported original copy.
            let do_stamps = opt_suppress_stamps.get_untracked();
            let do_deskew = opt_deskew.get_untracked();
            if do_deskew
                && let Ok(img_data) = ctx.get_image_data(0.0, 0.0, pw as f64, ph as f64)
            {
                let original_buf = img_data.data().0;
                // Estimate tilt on a stamp-muted analysis copy if toggled, then rotate the
                // UNFILTERED full-color buffer so every colored heading and seal is preserved.
                let deg = if do_stamps {
                    let ana =
                        akshar_types::suppress_stamps_rgba(&original_buf, pw as usize, ph as usize);
                    akshar_types::estimate_deskew_angle_rgba(&ana, pw as usize, ph as usize, 12.0)
                } else {
                    akshar_types::estimate_deskew_angle_rgba(
                        &original_buf,
                        pw as usize,
                        ph as usize,
                        12.0,
                    )
                };
                if deg.abs() >= 0.15 {
                    let rotated = akshar_types::rotate_rgba_bilinear(
                        &original_buf,
                        pw as usize,
                        ph as usize,
                        deg,
                    );
                    if let Ok(out_img) = web_sys::ImageData::new_with_u8_clamped_array_and_sh(
                        wasm_bindgen::Clamped(&rotated),
                        pw,
                        ph,
                    ) {
                        let _ = ctx.put_image_data(&out_img, 0.0, 0.0);
                    }
                }
            }
        }

        exporting.set(true);
        let fname = filename_sv.get_value();
        let domain = domain_sv.get_value();
        let on_imported = on_imported;
        let toast = toast;
        type BlobCbSlot = Rc<RefCell<Option<Closure<dyn FnMut(wasm_bindgen::JsValue)>>>>;
        let cb_slot: BlobCbSlot = Rc::new(RefCell::new(None));
        let cb_slot_inner = cb_slot.clone();
        let closure = Closure::wrap(Box::new(move |val: wasm_bindgen::JsValue| {
            let _ = cb_slot_inner.borrow_mut().take();
            if let Ok(blob) = val.dyn_into::<web_sys::Blob>() {
                let fname = fname.clone();
                let domain = domain.clone();
                spawn_local(async move {
                    match JsFuture::from(blob.array_buffer()).await {
                        Ok(ab) => {
                            let jpeg_bytes = js_sys::Uint8Array::new(&ab).to_vec();
                            match api::upload_cropped_image(&fname, jpeg_bytes, &domain).await {
                                Ok(doc) => on_imported.run(doc),
                                Err(e) => {
                                    toast.set(Some(format!("Image import failed: {e}")));
                                    exporting.set(false);
                                }
                            }
                        }
                        Err(e) => {
                            toast.set(Some(format!("Failed to read cropped image: {e:?}")));
                            exporting.set(false);
                        }
                    }
                });
            } else {
                toast.set(Some("Browser failed to encode cropped JPEG.".to_string()));
                exporting.set(false);
            }
        }) as Box<dyn FnMut(wasm_bindgen::JsValue)>);

        let call_res =
            out_canvas.to_blob_with_type(closure.as_ref().unchecked_ref(), "image/jpeg");
        *cb_slot.borrow_mut() = Some(closure);
        if let Err(e) = call_res {
            let _ = cb_slot.borrow_mut().take();
            toast.set(Some(format!("Crop export failed: {e:?}")));
            exporting.set(false);
        }
    };

    let prev_focus = StoredValue::new_local(a11y::capture_active_element());
    let modal_ref = NodeRef::<leptos::html::Div>::new();
    let cancel_btn_ref = NodeRef::<leptos::html::Button>::new();

    Effect::new(move |_| {
        if let Some(btn) = cancel_btn_ref.get() {
            let _ = btn.focus();
        }
    });

    on_cleanup(move || {
        a11y::restore_focus(prev_focus.get_value());
    });

    let cancel_for_key = on_cancel;
    let on_backdrop_keydown = move |ev: web_sys::KeyboardEvent| {
        if ev.key() == "Escape" {
            ev.stop_propagation();
            cancel_for_key.run(());
        } else if let Some(container) = modal_ref.get() {
            a11y::trap_dialog_tab_key(&ev, &container);
        }
    };

    view! {
        <div
            class="modal-backdrop"
            role="dialog"
            aria-modal="true"
            aria-labelledby="crop-modal-title"
            data-testid="image-crop-modal"
            on:keydown=on_backdrop_keydown
            on:click=move |ev: web_sys::MouseEvent| {
                if let Some(t) = ev.target()
                    && let Ok(el) = t.dyn_into::<web_sys::Element>()
                    && el.class_list().contains("modal-backdrop")
                {
                    on_cancel.run(());
                }
            }
        >
            <div class="modal-card crop-modal-card" node_ref=modal_ref>
                <div class="issue-modal-header">
                    <div>
                        <h2 id="crop-modal-title" style="margin: 0; font-size: 1.05rem;">
                            "Crop Archival Scan Before Import"
                        </h2>
                        <div style="font-size: 0.78rem; color: var(--ink-muted); margin-top: 0.15rem;">
                            {format!("{} · Drag corners to exclude rulers, color cards, or dark scanner margins", filename)}
                        </div>
                    </div>
                    <button
                        node_ref=cancel_btn_ref
                        type="button"
                        class="btn btn-sm"
                        aria-label="Cancel image import"
                        data-testid="crop-cancel-btn"
                        on:click=move |_| on_cancel.run(())
                    >
                        "✕"
                    </button>
                </div>

                <div class="issue-redact-toolbar" role="group" aria-label="Crop presets and rotation">
                    <button
                        type="button"
                        class=move || if active_mode.get() == AutoCropMode::Sheet { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                        data-testid="crop-preset-sheet"
                        aria-label="Auto-detect document sheet"
                        on:click=move |_| run_autocrop(AutoCropMode::Sheet, rot_quarters.get_untracked())
                    >
                        "Auto Sheet"
                    </button>
                    <button
                        type="button"
                        class=move || if active_mode.get() == AutoCropMode::TightText { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                        data-testid="crop-preset-tight"
                        aria-label="Crop tightly to printed text area"
                        on:click=move |_| run_autocrop(AutoCropMode::TightText, rot_quarters.get_untracked())
                    >
                        "Tight Text"
                    </button>
                    <button
                        type="button"
                        class=move || if active_mode.get() == AutoCropMode::Full { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                        data-testid="crop-preset-full"
                        aria-label="Use full image without cropping"
                        on:click=move |_| run_autocrop(AutoCropMode::Full, rot_quarters.get_untracked())
                    >
                        "Full Image"
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="crop-rotate-ccw"
                        aria-label="Rotate image 90 degrees counter-clockwise"
                        on:click=move |_| {
                            let next = (rot_quarters.get_untracked() + 3) % 4;
                            rot_quarters.set(next);
                            run_autocrop(active_mode.get_untracked(), next);
                        }
                    >
                        "↺ 90°"
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        data-testid="crop-rotate-cw"
                        aria-label="Rotate image 90 degrees clockwise"
                        on:click=move |_| {
                            let next = (rot_quarters.get_untracked() + 1) % 4;
                            rot_quarters.set(next);
                            run_autocrop(active_mode.get_untracked(), next);
                        }
                    >
                        "↻ 90°"
                    </button>
                    {
                        #[cfg(feature = "image-preprocess")]
                        {
                            view! {
                                <button
                                    type="button"
                                    class=move || if opt_deskew.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                    data-testid="crop-opt-deskew"
                                    aria-label="Auto-deskew tilted scan lines"
                                    aria-pressed=move || if opt_deskew.get() { "true" } else { "false" }
                                    on:click=move |_| opt_deskew.update(|v| *v = !*v)
                                >
                                    {move || {
                                        let d = deskew_deg_label.get();
                                        if opt_deskew.get() && d.abs() >= 0.15 {
                                            format!("Deskew ({d:+.1}°)")
                                        } else {
                                            "Deskew".to_string()
                                        }
                                    }}
                                </button>
                                <button
                                    type="button"
                                    class=move || if opt_suppress_stamps.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                    data-testid="crop-opt-stamps"
                                    aria-label="Preview suppressing colored ink stamps and seals (OCR copy only)"
                                    aria-pressed=move || if opt_suppress_stamps.get() { "true" } else { "false" }
                                    on:click=move |_| opt_suppress_stamps.update(|v| *v = !*v)
                                >
                                    "Mute Stamps"
                                </button>
                                <button
                                    type="button"
                                    class=move || if opt_sauvola.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                    data-testid="crop-opt-sauvola"
                                    aria-label="Preview Sauvola adaptive contrast binarization (OCR copy only)"
                                    aria-pressed=move || if opt_sauvola.get() { "true" } else { "false" }
                                    on:click=move |_| opt_sauvola.update(|v| *v = !*v)
                                >
                                    "OCR B&W"
                                </button>
                                <button
                                    type="button"
                                    class=move || if opt_line_boxes.get() { "btn btn-sm btn-emerald" } else { "btn btn-sm" }
                                    data-testid="crop-opt-lines"
                                    aria-label="Preview detected text line bounding boxes"
                                    aria-pressed=move || if opt_line_boxes.get() { "true" } else { "false" }
                                    on:click=move |_| opt_line_boxes.update(|v| *v = !*v)
                                >
                                    "Line Boxes"
                                </button>
                            }
                        }
                        #[cfg(not(feature = "image-preprocess"))]
                        {
                            None::<()>
                        }
                    }
                    <span class="mono" style="margin-left: auto; font-size: 0.74rem; color: var(--ink-muted);" data-testid="crop-dims-label">
                        {move || {
                            let (iw, ih) = img_dims.get();
                            let r = crop.get();
                            let (_, _, cw, ch) = r.to_pixels(iw, ih);
                            format!("{} × {} px ({:.0}% × {:.0}%)", cw, ch, r.width() * 100.0, r.height() * 100.0)
                        }}
                    </span>
                </div>

                {
                    #[cfg(feature = "image-preprocess")]
                    {
                        let on_download_ocr_copy = move |_| {
                            if !ready.get_untracked() {
                                return;
                            }
                            let Some(img) = img_holder.get_value() else {
                                return;
                            };
                            let rot = rot_quarters.get_untracked();
                            let rect = crop.get_untracked();
                            let Some((full_rot, _, _)) = render_rotated_to_canvas(&img, rot, 3200)
                            else {
                                return;
                            };
                            let (px, py, pw, ph) =
                                rect.to_pixels(full_rot.width(), full_rot.height());
                            let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
                                return;
                            };
                            let Ok(out_el) = doc.create_element("canvas") else {
                                return;
                            };
                            let Ok(out_canvas) = out_el.dyn_into::<HtmlCanvasElement>() else {
                                return;
                            };
                            out_canvas.set_width(pw);
                            out_canvas.set_height(ph);
                            let Ok(Some(ctx_val)) = out_canvas.get_context("2d") else {
                                return;
                            };
                            let Ok(ctx) = ctx_val.dyn_into::<CanvasRenderingContext2d>() else {
                                return;
                            };
                            ctx.set_fill_style_str("#ffffff");
                            ctx.fill_rect(0.0, 0.0, pw as f64, ph as f64);
                            if ctx
                                .draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                                    &full_rot,
                                    px as f64,
                                    py as f64,
                                    pw as f64,
                                    ph as f64,
                                    0.0,
                                    0.0,
                                    pw as f64,
                                    ph as f64,
                                )
                                .is_err()
                            {
                                return;
                            }
                            let do_stamps = opt_suppress_stamps.get_untracked();
                            let do_deskew = opt_deskew.get_untracked();
                            let do_sauvola = opt_sauvola.get_untracked();
                            if let Ok(img_data) = ctx.get_image_data(0.0, 0.0, pw as f64, ph as f64)
                            {
                                let mut buf = img_data.data().0;
                                if do_stamps {
                                    buf = akshar_types::suppress_stamps_rgba(
                                        &buf,
                                        pw as usize,
                                        ph as usize,
                                    );
                                }
                                if do_deskew {
                                    let deg = akshar_types::estimate_deskew_angle_rgba(
                                        &buf,
                                        pw as usize,
                                        ph as usize,
                                        12.0,
                                    );
                                    if deg.abs() >= 0.15 {
                                        buf = akshar_types::rotate_rgba_bilinear(
                                            &buf,
                                            pw as usize,
                                            ph as usize,
                                            deg,
                                        );
                                    }
                                }
                                if do_sauvola {
                                    let rad = (pw.min(ph) as usize / 40).clamp(10, 28);
                                    buf = akshar_types::sauvola_binarize_rgba(
                                        &buf,
                                        pw as usize,
                                        ph as usize,
                                        rad,
                                        0.22,
                                    );
                                }
                                if let Ok(out_img) =
                                    web_sys::ImageData::new_with_u8_clamped_array_and_sh(
                                        wasm_bindgen::Clamped(&buf),
                                        pw,
                                        ph,
                                    )
                                {
                                    let _ = ctx.put_image_data(&out_img, 0.0, 0.0);
                                }
                            }
                            let base_name = filename_sv.get_value();
                            let stem = base_name
                                .rsplit_once('.')
                                .map(|(s, _)| s)
                                .unwrap_or(base_name.as_str());
                            let out_name = format!("{stem}.ocr-cleaned.jpg");
                            type OcrBlobCb =
                                Rc<RefCell<Option<Closure<dyn FnMut(wasm_bindgen::JsValue)>>>>;
                            let slot: OcrBlobCb = Rc::new(RefCell::new(None));
                            let slot_inner = slot.clone();
                            let cb = Closure::wrap(Box::new(move |val: wasm_bindgen::JsValue| {
                                let _ = slot_inner.borrow_mut().take();
                                if let Ok(blob) = val.dyn_into::<web_sys::Blob>()
                                    && let Ok(url) = Url::create_object_url_with_blob(&blob)
                                    && let Some(doc) = web_sys::window().and_then(|w| w.document())
                                    && let Ok(el) = doc.create_element("a")
                                    && let Ok(a) = el.dyn_into::<web_sys::HtmlAnchorElement>()
                                {
                                    a.set_href(&url);
                                    a.set_download(&out_name);
                                    a.click();
                                    let _ = Url::revoke_object_url(&url);
                                    toast.set(Some(format!(
                                        "Downloaded separate OCR derivative ({out_name}); original colors preserved."
                                    )));
                                }
                            })
                                as Box<dyn FnMut(wasm_bindgen::JsValue)>);
                            let res = out_canvas
                                .to_blob_with_type(cb.as_ref().unchecked_ref(), "image/jpeg");
                            *slot.borrow_mut() = Some(cb);
                            if res.is_err() {
                                let _ = slot.borrow_mut().take();
                            }
                        };
                        view! {
                            <Show when=move || opt_suppress_stamps.get() || opt_sauvola.get()>
                                <div
                                    class="row"
                                    role="status"
                                    data-testid="crop-ocr-preview-notice"
                                    style="justify-content: space-between; gap: 0.5rem; margin-bottom: 0.5rem; padding: 0.45rem 0.65rem; border-radius: 7px; background: var(--amber-soft); border: 1px solid #f59e0b; color: #78350f; font-size: 0.78rem;"
                                >
                                    <span>
                                        "OCR preview only — colored headings, dates, and stamps are kept intact in the imported original. Color-based filters cannot distinguish a red heading from a red seal in the same ink."
                                    </span>
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        data-testid="crop-download-ocr-copy-btn"
                                        aria-label="Download separate OCR-cleaned image copy"
                                        on:click=on_download_ocr_copy
                                    >
                                        "Download OCR Copy"
                                    </button>
                                </div>
                            </Show>
                        }
                    }
                    #[cfg(not(feature = "image-preprocess"))]
                    {
                        None::<()>
                    }
                }

                <div class="issue-canvas-stage crop-canvas-stage">
                    <Show when=move || load_error.get().is_some()>
                        <div class="issue-canvas-empty" role="alert">
                            {move || load_error.get().unwrap_or_default()}
                        </div>
                    </Show>
                    <Show when=move || load_error.get().is_none() && !ready.get()>
                        <div class="issue-canvas-empty">"Decoding image & detecting document edges..."</div>
                    </Show>
                    <canvas
                        node_ref=canvas_ref
                        class="issue-redact-canvas crop-preview-canvas"
                        data-testid="image-crop-canvas"
                        style=move || if ready.get() { "display: block;" } else { "display: none;" }
                        on:pointerdown=on_pointer_down
                        on:pointermove=on_pointer_move
                        on:pointerup=end_drag
                        on:pointercancel=end_drag
                    ></canvas>
                </div>

                <div class="issue-modal-footer">
                    <button
                        type="button"
                        class="btn"
                        on:click=move |_| on_cancel.run(())
                        disabled=move || exporting.get()
                    >
                        "Cancel"
                    </button>
                    <button
                        type="button"
                        class="btn btn-primary"
                        data-testid="crop-confirm-btn"
                        disabled=move || !ready.get() || exporting.get()
                        on:click=on_confirm
                    >
                        {move || if exporting.get() { "Importing Cropped Scan..." } else { "Import Cropped Scan →" }}
                    </button>
                </div>
            </div>
        </div>
    }
}

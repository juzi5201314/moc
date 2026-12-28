//! Image Playground HTTP API 路由处理器。

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use axum::Json;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use moc_i18n::t;
use moc_llm::{ImageGenParams, ImageInputFile};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;

use crate::media::{CachePolicy, MediaFileError, MediaServeOptions};
use crate::{AppState, origin_allowed};

use super::codec;
use super::config::{
    AnimatedOutputFormat, OutputCompressionConfig, OutputCompressionFormat, PlaygroundConfig,
};
use super::reveal;
use super::service::{GenerationStart, MutationOutcome, ServiceError};
use super::store::{
    self, FavoriteFolder, FavoritePreset, ImageOrigin, PlaygroundSession, PlaygroundSessionSummary,
    PlaygroundTurn, StoredImage, TurnError, TurnInputRef,
};

// 同时最多读取两个上传请求，结合单请求体积限制约束进程内上传缓冲区。
const MAX_CONCURRENT_UPLOAD_READS: usize = 2;
static UPLOAD_READ_SEMAPHORE: Semaphore = Semaphore::const_new(MAX_CONCURRENT_UPLOAD_READS);

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    raw_body: Option<String>,
}

fn err_response(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: message.into(),
            status: None,
            raw_body: None,
        }),
    )
        .into_response()
}

fn service_err_response(error: ServiceError) -> Response {
    match error {
        ServiceError::BadRequest(msg) => err_response(StatusCode::BAD_REQUEST, msg),
        ServiceError::NotFound(msg) => err_response(StatusCode::NOT_FOUND, msg),
        ServiceError::Internal(msg) => err_response(StatusCode::INTERNAL_SERVER_ERROR, msg),
    }
}

fn check_origin(headers: &HeaderMap) -> Result<(), Response> {
    if !origin_allowed(headers) {
        return Err(err_response(
            StatusCode::FORBIDDEN,
            t!("web.err.write_denied"),
        ));
    }
    Ok(())
}

// ---------- 模型列表 ----------

#[derive(Serialize)]
pub struct ImageModelRow {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub protocol: String,
}

#[derive(Serialize)]
pub struct ModelsResponse {
    pub models: Vec<ImageModelRow>,
}

fn protocol_wire_name(protocol: moc_llm::Protocol) -> String {
    match protocol {
        moc_llm::Protocol::OpenAiChat => "openai_chat",
        moc_llm::Protocol::OpenAiResponses => "openai_responses",
        moc_llm::Protocol::AnthropicMessages => "anthropic_messages",
        moc_llm::Protocol::GeminiGenerateContent => "gemini_generate_content",
    }
    .to_owned()
}

pub async fn list_models(State(state): State<AppState>) -> Json<ModelsResponse> {
    let models = state
        .core
        .available_image_models()
        .into_iter()
        .map(|m| ImageModelRow {
            id: m.id,
            provider: m.provider_id,
            name: m.model_id,
            protocol: protocol_wire_name(m.protocol),
        })
        .collect();
    Json(ModelsResponse { models })
}

// ---------- 配置 ----------

#[derive(Serialize)]
pub struct ConfigResponse {
    pub config: PlaygroundConfig,
    pub resolved_storage_dir: String,
}

pub async fn get_config(State(state): State<AppState>) -> Response {
    let home = state.core.config_home();
    match state.image_playground.config_and_dir(&home).await {
        Ok(pair) => Json(ConfigResponse {
            config: pair.0.clone(),
            resolved_storage_dir: pair.1.to_string_lossy().into_owned(),
        })
        .into_response(),
        Err(error) => service_err_response(error),
    }
}

pub async fn put_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(next): Json<PlaygroundConfig>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state.image_playground.update_config(&home, next).await {
        Ok(pair) => Json(ConfigResponse {
            config: pair.0.clone(),
            resolved_storage_dir: pair.1.to_string_lossy().into_owned(),
        })
        .into_response(),
        Err(error) => service_err_response(error),
    }
}

pub async fn open_storage_dir(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    let dir = match state.image_playground.storage_dir(&home).await {
        Ok(dir) => dir,
        Err(error) => return service_err_response(error),
    };
    let _ = tokio::fs::create_dir_all(&dir).await;
    match reveal::reveal_in_file_manager(&dir).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(error) => err_response(StatusCode::BAD_REQUEST, error.to_string()),
    }
}

// ---------- 会话 ----------

#[derive(Serialize)]
pub struct SessionsResponse {
    pub sessions: Vec<PlaygroundSessionSummary>,
}

pub async fn list_sessions(State(state): State<AppState>) -> Response {
    let home = state.core.config_home();
    match state.image_playground.index_snapshot(&home).await {
        Ok(index) => Json(SessionsResponse {
            sessions: index.summaries(),
        })
        .into_response(),
        Err(error) => service_err_response(error),
    }
}

#[derive(Deserialize, Default)]
pub struct CreateSessionBody {
    pub title: Option<String>,
    pub model: Option<String>,
    pub params: Option<ImageGenParams>,
}

#[derive(Serialize)]
pub struct SessionDetailResponse {
    pub session: PlaygroundSession,
    pub images: HashMap<String, ImageDto>,
}

pub async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<CreateSessionBody>>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let body = body.map(|b| b.0).unwrap_or_default();
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let now = store::now_ms();
            let session = PlaygroundSession {
                id: store::new_id(),
                title: body
                    .title
                    .map(|t| t.trim().to_owned())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| t!("web.playground.default_session_title").into_owned()),
                created_at_ms: now,
                updated_at_ms: now,
                model: body.model,
                params: body.params.unwrap_or_default(),
                turns: Vec::new(),
            };
            index.sessions.push(session.clone());
            Ok(MutationOutcome::Commit {
                result: session,
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(session) => Json(SessionDetailResponse {
            session,
            images: HashMap::new(),
        })
        .into_response(),
        Err(error) => service_err_response(error),
    }
}

pub async fn get_session(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let home = state.core.config_home();
    let index = match state.image_playground.index_snapshot(&home).await {
        Ok(index) => index,
        Err(error) => return service_err_response(error),
    };
    let Some(session) = index.sessions.iter().find(|s| s.id == id).cloned() else {
        return err_response(
            StatusCode::NOT_FOUND,
            t!("web.playground.session_not_found"),
        );
    };
    let mut images = HashMap::new();
    for turn in &session.turns {
        for out_id in turn.outputs.iter().chain(turn.thought_outputs.iter()) {
            if let Some(img) = index.images.get(out_id) {
                images.insert(
                    out_id.clone(),
                    ImageDto::from_stored(
                        img,
                        index.is_favorite(out_id),
                        index.favorite_folder_of(out_id),
                    ),
                );
            }
        }
        for input in &turn.inputs {
            if let Some(img_id) = &input.image_id
                && let Some(img) = index.images.get(img_id)
            {
                images.insert(
                    img_id.clone(),
                    ImageDto::from_stored(
                        img,
                        index.is_favorite(img_id),
                        index.favorite_folder_of(img_id),
                    ),
                );
            }
        }
    }
    Json(SessionDetailResponse { session, images }).into_response()
}

#[derive(Deserialize)]
pub struct PatchSessionBody {
    pub title: Option<String>,
    pub model: Option<String>,
    pub params: Option<ImageGenParams>,
}

pub async fn patch_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PatchSessionBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let Some(session) = index.sessions.iter_mut().find(|s| s.id == id) else {
                return Ok(MutationOutcome::Unchanged(None));
            };
            if let Some(title) = body.title.map(|t| t.trim().to_owned())
                && !title.is_empty()
            {
                session.title = title;
            }
            if let Some(model) = body.model {
                session.model = if model.trim().is_empty() {
                    None
                } else {
                    Some(model)
                };
            }
            if let Some(params) = body.params {
                session.params = params;
            }
            session.updated_at_ms = store::now_ms();
            let updated = session.clone();
            Ok(MutationOutcome::Commit {
                result: Some(updated),
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(Some(session)) => Json(serde_json::json!({ "session": session })).into_response(),
        Ok(None) => err_response(
            StatusCode::NOT_FOUND,
            t!("web.playground.session_not_found"),
        ),
        Err(error) => service_err_response(error),
    }
}

#[derive(Deserialize, Default)]
pub struct DeleteSessionQuery {
    pub delete_unfavorited: Option<bool>,
}

pub async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteSessionQuery>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    let delete_unfavorited = query.delete_unfavorited.unwrap_or(true);
    match state
        .image_playground
        .delete_session(&home, id, delete_unfavorited)
        .await
    {
        Ok(removed_image_ids) => Json(serde_json::json!({
            "ok": true,
            "removed_image_ids": removed_image_ids,
        }))
        .into_response(),
        Err(error) => service_err_response(error),
    }
}

// ---------- 生成 / 编辑 ----------

#[derive(Debug, Clone, Deserialize)]
pub struct UploadRefInput {
    pub upload_id: String,
    #[serde(default)]
    pub filename: Option<String>,
}

#[derive(Serialize)]
pub struct GenerateResponse {
    pub turn: PlaygroundTurn,
    pub images: Vec<ImageDto>,
    pub session_title: String,
}

enum PrepOutcome {
    Ready(Vec<ImageInputFile>, Vec<TurnInputRef>, store::PendingFiles),
    Cancelled,
}

enum TranscodeOutcome {
    Ready {
        outputs: Vec<StoredImage>,
        thought_outputs: Vec<StoredImage>,
        staged: store::PendingFiles,
    },
    Cancelled,
}

pub async fn generate(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let upload_permit = match UPLOAD_READ_SEMAPHORE.acquire().await {
        Ok(permit) => permit,
        Err(_) => {
            return err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                t!("web.playground.upload_permit_unavailable"),
            );
        }
    };

    let mut prompt = String::new();
    let mut model_selector = String::new();
    let mut params = ImageGenParams::default();
    let mut source_image_ids: Vec<String> = Vec::new();
    let mut source_uploads: Vec<UploadRefInput> = Vec::new();
    let mut uploaded_files: Vec<(String, String, Vec<u8>)> = Vec::new();

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return err_response(
                    error.status(),
                    t!("web.playground.multipart_read_failed", error = error),
                );
            }
        };
        let name = field.name().unwrap_or_default().to_owned();
        match name.as_str() {
            "prompt" => {
                prompt = match field.text().await {
                    Ok(text) => text,
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
            }
            "model" => {
                model_selector = match field.text().await {
                    Ok(text) => text.trim().to_owned(),
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
            }
            "params" => {
                let text = match field.text().await {
                    Ok(text) => text,
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
                if !text.trim().is_empty() {
                    match serde_json::from_str::<ImageGenParams>(&text) {
                        Ok(parsed) => params = parsed,
                        Err(error) => {
                            return err_response(
                                StatusCode::BAD_REQUEST,
                                t!("web.playground.invalid_params_json", error = error),
                            );
                        }
                    }
                }
            }
            "source_image_ids" => {
                let text = match field.text().await {
                    Ok(text) => text,
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
                if !text.trim().is_empty() {
                    match serde_json::from_str::<Vec<String>>(&text) {
                        Ok(ids) => source_image_ids = ids,
                        Err(error) => {
                            return err_response(
                                StatusCode::BAD_REQUEST,
                                t!("web.playground.invalid_ref_ids", error = error),
                            );
                        }
                    }
                }
            }
            "source_uploads" => {
                let text = match field.text().await {
                    Ok(text) => text,
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
                if !text.trim().is_empty() {
                    match serde_json::from_str::<Vec<UploadRefInput>>(&text) {
                        Ok(refs) => source_uploads = refs,
                        Err(error) => {
                            return err_response(
                                StatusCode::BAD_REQUEST,
                                t!("web.playground.invalid_upload_refs", error = error),
                            );
                        }
                    }
                }
            }
            "images" | "image" => {
                let filename = field
                    .file_name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "image.png".into());
                let mime = field
                    .content_type()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "application/octet-stream".into());
                match field.bytes().await {
                    Ok(bytes) if !bytes.is_empty() => {
                        uploaded_files.push((filename, mime, bytes.to_vec()));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.upload_read_failed", error = error),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let prompt_trimmed = prompt.trim().to_owned();
    if prompt_trimmed.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            t!("web.playground.prompt_required"),
        );
    }
    if model_selector.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, t!("web.playground.model_required"));
    }

    let (protocol, generate) = match state.core.prepare_image_request(&model_selector) {
        Ok(request) => request,
        Err(error) => return err_response(StatusCode::BAD_REQUEST, error),
    };
    let is_gemini = protocol == moc_llm::Protocol::GeminiGenerateContent;
    let params = if is_gemini {
        ImageGenParams {
            n: params.n.filter(|&n| n > 0).map(|n| n.min(8)),
            aspect_ratio: params.aspect_ratio,
            image_size: params.image_size,
            extra_params: params.extra_params,
            ..Default::default()
        }
    } else {
        params
    };

    let home = state.core.config_home();
    // 持写锁原子校验会话存在、读取参考图记录并注册取消令牌，消除与删除会话间的竞态窗口。
    let GenerationStart {
        config: pg_cfg,
        storage_dir,
        ref_records,
        flight,
    } = match state
        .image_playground
        .begin_generation(&home, &session_id, &source_image_ids)
        .await
    {
        Ok(start) => start,
        Err(error) => return service_err_response(error),
    };

    let has_requested_inputs =
        !ref_records.is_empty() || !source_uploads.is_empty() || !uploaded_files.is_empty();

    // 准备 Edit 输入图；新上传图只暂存，保存可重试的轮次时再归档。
    let input_compress = pg_cfg.input_compress.clone();
    let dir_for_inputs = storage_dir.clone();
    let cancel_for_prep = flight.cancel.clone();
    let prep_outcome = match moc_shared::task::spawn_blocking(move || {
        let _upload_permit = upload_permit;
        let mut api_inputs = Vec::new();
        let mut turn_inputs = Vec::new();
        let mut pending = store::PendingFiles::default();

        for (img_id, filename, mime, path) in ref_records {
            if cancel_for_prep.is_cancelled() {
                return Ok(PrepOutcome::Cancelled);
            }
            let raw = std::fs::read(&path).map_err(|e| {
                anyhow::anyhow!(
                    "{}",
                    t!(
                        "web.playground.ref_read_failed",
                        filename = filename,
                        error = e
                    )
                )
            })?;
            let prepared = codec::prepare_edit_input(&raw, Some(&mime), &input_compress)?;
            api_inputs.push(ImageInputFile {
                filename: replace_ext(&filename, &prepared.extension),
                mime_type: prepared.mime_type.clone(),
                bytes: prepared.bytes,
            });
            turn_inputs.push(TurnInputRef {
                image_id: Some(img_id),
                upload_id: None,
                filename,
                mime_type: mime,
            });
        }

        for up_ref in source_uploads {
            if cancel_for_prep.is_cancelled() {
                return Ok(PrepOutcome::Cancelled);
            }
            if !is_safe_upload_id(&up_ref.upload_id) {
                anyhow::bail!("{}", t!("web.playground.invalid_upload_id"));
            }
            let path = dir_for_inputs.join("uploads").join(&up_ref.upload_id);
            let raw = pending.read_upload(&path).map_err(|e| {
                anyhow::anyhow!(
                    "{}",
                    t!(
                        "web.playground.temp_ref_read_failed",
                        id = up_ref.upload_id,
                        error = e
                    )
                )
            })?;
            let meta = codec::inspect_image(&raw, None)?;
            let prepared = codec::prepare_edit_input(&raw, Some(&meta.mime_type), &input_compress)?;
            let filename = up_ref
                .filename
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&up_ref.upload_id)
                .to_owned();
            api_inputs.push(ImageInputFile {
                filename: replace_ext(&filename, &prepared.extension),
                mime_type: prepared.mime_type.clone(),
                bytes: prepared.bytes,
            });
            turn_inputs.push(TurnInputRef {
                image_id: None,
                upload_id: Some(up_ref.upload_id),
                filename,
                mime_type: meta.mime_type,
            });
        }

        for (filename, mime, raw) in uploaded_files {
            if cancel_for_prep.is_cancelled() {
                return Ok(PrepOutcome::Cancelled);
            }
            let meta = codec::inspect_image(&raw, Some(&mime))?;
            let upload_id = pending.upload(&dir_for_inputs, &meta.extension, &raw)?;
            let prepared = codec::prepare_edit_input(&raw, Some(&mime), &input_compress)?;
            api_inputs.push(ImageInputFile {
                filename: replace_ext(&filename, &prepared.extension),
                mime_type: prepared.mime_type.clone(),
                bytes: prepared.bytes,
            });
            turn_inputs.push(TurnInputRef {
                image_id: None,
                upload_id: Some(upload_id),
                filename,
                mime_type: meta.mime_type,
            });
        }

        Ok::<_, anyhow::Error>(PrepOutcome::Ready(api_inputs, turn_inputs, pending))
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return err_response(StatusCode::BAD_REQUEST, error.to_string()),
        Err(error) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };

    let started = Instant::now();
    let (call_result, turn_inputs, mode, mut pending) = match prep_outcome {
        PrepOutcome::Cancelled => (
            Err(moc_llm::ImageGenError::Transport(
                t!("web.playground.generation_cancelled").into_owned(),
            )),
            Vec::new(),
            if has_requested_inputs {
                "edit"
            } else {
                "generate"
            }
            .to_owned(),
            store::PendingFiles::default(),
        ),
        PrepOutcome::Ready(api_inputs, turn_inputs, pending) => {
            let mut effective_params = params.clone();
            if !is_gemini && !api_inputs.is_empty() && effective_params.edit_encoding.is_none() {
                effective_params.edit_encoding = Some(pg_cfg.default_edit_encoding);
            }
            let mode = if api_inputs.is_empty() {
                "generate".to_owned()
            } else {
                "edit".to_owned()
            };
            let res = if flight.cancel.is_cancelled() {
                Err(moc_llm::ImageGenError::Transport(
                    t!("web.playground.generation_cancelled").into_owned(),
                ))
            } else {
                tokio::select! {
                    biased;
                    _ = flight.cancel.cancelled() => Err(moc_llm::ImageGenError::Transport(t!("web.playground.generation_cancelled").into_owned())),
                    res = generate(&prompt_trimmed, &api_inputs, &effective_params) => res,
                }
            };
            (res, turn_inputs, mode, pending)
        }
    };
    let duration_ms = started.elapsed().as_millis() as u64;

    let turn_id = store::new_id();
    let now = store::now_ms();

    let final_error = match call_result {
        Ok(resp) => {
            // 阻塞线程池执行本地转码并写盘，期间持续响应取消。
            let compression = pg_cfg.compression.clone();
            let dir_for_write = storage_dir.clone();
            let sid_clone = session_id.clone();
            let tid_clone = turn_id.clone();
            let model_clone = model_selector.clone();
            let prompt_clone = prompt_trimmed.clone();
            let cancel_for_transcode = flight.cancel.clone();

            let thought_text = resp.thought_text;
            let transcode_outcome = match moc_shared::task::spawn_blocking(move || {
                let mut staged = store::PendingFiles::default();
                let mut outputs: Vec<StoredImage> = Vec::with_capacity(resp.images.len());
                let mut thought_outputs: Vec<StoredImage> =
                    Vec::with_capacity(resp.thought_images.len());
                let batches = [
                    (resp.images, ImageOrigin::Generated),
                    (resp.thought_images, ImageOrigin::ThoughtDraft),
                ];
                for (items, origin) in batches {
                    for item in items {
                        if cancel_for_transcode.is_cancelled() {
                            return Ok(TranscodeOutcome::Cancelled);
                        }
                        let encoded = codec::transcode_output(
                            item.bytes,
                            item.mime_hint.as_deref(),
                            &compression,
                        )?;
                        let img_id = store::new_id();
                        let file_path = staged.generated(
                            &dir_for_write,
                            &img_id,
                            &encoded.extension,
                            &encoded.bytes,
                        )?;
                        let filename = format!("{img_id}.{}", encoded.extension);
                        let stored_item = StoredImage {
                            id: img_id,
                            origin,
                            session_id: Some(sid_clone.clone()),
                            turn_id: Some(tid_clone.clone()),
                            created_at_ms: now,
                            model: Some(model_clone.clone()),
                            prompt: Some(prompt_clone.clone()),
                            revised_prompt: item.revised_prompt,
                            width: encoded.width,
                            height: encoded.height,
                            format: encoded.format,
                            extension: encoded.extension,
                            mime_type: encoded.mime_type,
                            is_animated: encoded.is_animated,
                            size_bytes: encoded.bytes.len() as u64,
                            original_size_bytes: encoded.original_size_bytes,
                            original_format: encoded.original_format,
                            file_path: file_path.to_string_lossy().into_owned(),
                            filename,
                        };
                        match origin {
                            ImageOrigin::ThoughtDraft => thought_outputs.push(stored_item),
                            _ => outputs.push(stored_item),
                        }
                    }
                }
                Ok::<_, anyhow::Error>(TranscodeOutcome::Ready {
                    outputs,
                    thought_outputs,
                    staged,
                })
            })
            .await
            {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(error)) => {
                    return err_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        t!("web.playground.save_or_compress_failed", error = error),
                    );
                }
                Err(error) => {
                    return err_response(StatusCode::INTERNAL_SERVER_ERROR, error.to_string());
                }
            };

            match transcode_outcome {
                TranscodeOutcome::Cancelled => Some(moc_llm::ImageGenError::Transport(
                    t!("web.playground.generation_cancelled").into_owned(),
                )),
                TranscodeOutcome::Ready { .. } if flight.cancel.is_cancelled() => {
                    Some(moc_llm::ImageGenError::Transport(
                        t!("web.playground.generation_cancelled").into_owned(),
                    ))
                }
                TranscodeOutcome::Ready {
                    outputs,
                    thought_outputs,
                    staged,
                } => {
                    pending.extend(staged);
                    let revised_prompt = outputs.iter().find_map(|img| img.revised_prompt.clone());
                    let output_ids: Vec<String> =
                        outputs.iter().map(|img| img.id.clone()).collect();
                    let thought_output_ids: Vec<String> =
                        thought_outputs.iter().map(|img| img.id.clone()).collect();
                    let turn = PlaygroundTurn {
                        id: turn_id,
                        created_at_ms: now,
                        model: model_selector.clone(),
                        mode,
                        prompt: prompt_trimmed.clone(),
                        params,
                        inputs: turn_inputs,
                        outputs: output_ids,
                        thought_outputs: thought_output_ids,
                        thought_text,
                        revised_prompt,
                        duration_ms,
                        error: None,
                    };

                    let mut all_encoded = outputs;
                    all_encoded.extend(thought_outputs);
                    let dtos: Vec<ImageDto> = all_encoded
                        .iter()
                        .map(|img| ImageDto::from_stored(img, false, None))
                        .collect();
                    let derived_title = derive_title(&prompt_trimmed);

                    return match state
                        .image_playground
                        .commit_generation_turn(
                            storage_dir,
                            session_id,
                            model_selector,
                            now,
                            turn.clone(),
                            all_encoded,
                            pending,
                            derived_title,
                        )
                        .await
                    {
                        Ok(Some(session_title)) => Json(GenerateResponse {
                            turn,
                            images: dtos,
                            session_title,
                        })
                        .into_response(),
                        Ok(None) => err_response(
                            StatusCode::NOT_FOUND,
                            t!("web.playground.session_not_found"),
                        ),
                        Err(error) => service_err_response(error),
                    };
                }
            }
        }
        Err(error) => Some(error),
    };

    let error = final_error.expect("成功路径已提前返回");
    // 失败或取消轮次仅在会话仍存在时保存，便于用户原样查看报错并一键重试。
    let turn_error = TurnError {
        status: error.upstream_status(),
        message: error.to_string(),
        raw_body: error.display_body(),
    };
    let turn = PlaygroundTurn {
        id: turn_id,
        created_at_ms: now,
        model: model_selector.clone(),
        mode,
        prompt: prompt_trimmed.clone(),
        params,
        inputs: turn_inputs,
        outputs: Vec::new(),
        thought_outputs: Vec::new(),
        thought_text: None,
        revised_prompt: None,
        duration_ms,
        error: Some(turn_error),
    };
    let derived_title = derive_title(&prompt_trimmed);
    match state
        .image_playground
        .commit_generation_turn(
            storage_dir,
            session_id,
            model_selector,
            now,
            turn.clone(),
            Vec::new(),
            pending,
            derived_title,
        )
        .await
    {
        Ok(Some(session_title)) => Json(GenerateResponse {
            turn,
            images: Vec::new(),
            session_title,
        })
        .into_response(),
        Ok(None) => err_response(
            StatusCode::NOT_FOUND,
            t!("web.playground.session_not_found"),
        ),
        Err(error) => service_err_response(error),
    }
}

pub async fn cancel_generate(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    state.image_playground.cancel_session(&session_id);
    Json(serde_json::json!({ "ok": true })).into_response()
}

// ---------- 图片、画廊与收藏 ----------

#[derive(Debug, Clone, Serialize)]
pub struct ImageDto {
    #[serde(flatten)]
    pub image: StoredImage,
    pub favorite: bool,
    pub favorite_folder_id: Option<String>,
}

impl ImageDto {
    fn from_stored(
        image: &StoredImage,
        favorite: bool,
        favorite_folder_id: Option<String>,
    ) -> Self {
        Self {
            image: image.clone(),
            favorite,
            favorite_folder_id,
        }
    }
}

#[derive(Deserialize, Default)]
pub struct ListImagesQuery {
    pub scope: Option<String>,
}

#[derive(Serialize)]
pub struct ImagesResponse {
    pub images: Vec<ImageDto>,
}

pub async fn list_images(
    State(state): State<AppState>,
    Query(query): Query<ListImagesQuery>,
) -> Response {
    let home = state.core.config_home();
    let index = match state.image_playground.index_snapshot(&home).await {
        Ok(index) => index,
        Err(error) => return service_err_response(error),
    };
    let scope = query.scope.unwrap_or_else(|| "gallery".into());
    let images = if scope == "favorites" {
        index
            .favorites
            .iter()
            .filter_map(|id| index.images.get(id))
            .map(|img| ImageDto::from_stored(img, true, index.favorite_folder_of(&img.id)))
            .collect::<Vec<_>>()
    } else {
        let mut items: Vec<_> = index
            .images
            .values()
            .filter(|img| img.origin == ImageOrigin::Generated)
            .map(|img| {
                ImageDto::from_stored(
                    img,
                    index.is_favorite(&img.id),
                    index.favorite_folder_of(&img.id),
                )
            })
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.image.created_at_ms));
        items
    };
    Json(ImagesResponse { images }).into_response()
}

/// 直接上传本地参考图到收藏夹（支持可选 `folder_id` 字段归入指定收藏文件夹）。
pub async fn upload_favorites(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let upload_permit = match UPLOAD_READ_SEMAPHORE.acquire().await {
        Ok(permit) => permit,
        Err(_) => {
            return err_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                t!("web.playground.upload_permit_unavailable"),
            );
        }
    };
    let mut files: Vec<(String, String, Vec<u8>)> = Vec::new();
    let mut folder_id: Option<String> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return err_response(
                    error.status(),
                    t!("web.playground.multipart_read_failed", error = error),
                );
            }
        };
        match field.name() {
            Some("folder_id") => {
                let text = match field.text().await {
                    Ok(text) => text,
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.field_read_failed", error = error),
                        );
                    }
                };
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    folder_id = Some(trimmed.to_owned());
                }
            }
            Some("files" | "file" | "images" | "image") => {
                let filename = field
                    .file_name()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "reference.png".into());
                let mime = field
                    .content_type()
                    .map(str::to_owned)
                    .unwrap_or_else(|| "application/octet-stream".into());
                match field.bytes().await {
                    Ok(bytes) if !bytes.is_empty() => {
                        files.push((filename, mime, bytes.to_vec()));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return err_response(
                            error.status(),
                            t!("web.playground.upload_read_failed", error = error),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    if files.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            t!("web.playground.at_least_one_image"),
        );
    }

    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, dir, index, pending| {
            let _upload_permit = upload_permit;
            // 先校验全部上传文件，避免批量上传中途失败留下孤立磁盘文件。
            let mut inspected = Vec::with_capacity(files.len());
            for (filename, mime, bytes) in files {
                let meta = codec::inspect_image(&bytes, Some(&mime))
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                inspected.push((filename, bytes, meta));
            }

            let valid_folder = folder_id.filter(|fid| index.has_favorite_folder(fid));
            let mut added = Vec::new();
            for (filename, bytes, meta) in inspected {
                let id = store::new_id();
                let file_path = pending
                    .favorite(dir, &id, &meta.extension, &bytes)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                let img = StoredImage {
                    id: id.clone(),
                    origin: ImageOrigin::UploadedFavorite,
                    session_id: None,
                    turn_id: None,
                    created_at_ms: store::now_ms(),
                    model: None,
                    prompt: None,
                    revised_prompt: None,
                    width: meta.width,
                    height: meta.height,
                    format: meta.format.clone(),
                    extension: meta.extension,
                    mime_type: meta.mime_type,
                    is_animated: meta.is_animated,
                    size_bytes: bytes.len() as u64,
                    original_size_bytes: bytes.len() as u64,
                    original_format: meta.format,
                    file_path: file_path.to_string_lossy().into_owned(),
                    filename,
                };
                index.images.insert(id.clone(), img.clone());
                index.set_favorite(&id, true);
                if let Some(ref fid) = valid_folder {
                    let _ = index.set_favorite_image_folder(&id, Some(fid.clone()));
                }
                added.push(ImageDto::from_stored(&img, true, valid_folder.clone()));
            }
            Ok(MutationOutcome::Commit {
                result: added,
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(images) => Json(ImagesResponse { images }).into_response(),
        Err(error) => service_err_response(error),
    }
}

/// 区分 JSON 中字段未提供 (`None`) 与显式设为 `null` (`Some(None)`)。
fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Deserialize)]
pub struct ToggleFavoriteBody {
    pub favorite: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub folder_id: Option<Option<String>>,
}

pub async fn toggle_favorite(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ToggleFavoriteBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            if !index.images.contains_key(&id) {
                return Ok(MutationOutcome::Unchanged(None));
            }
            if let Some(fav) = body.favorite {
                index.set_favorite(&id, fav);
            }
            if let Some(folder_opt) = body.folder_id {
                let normalized = folder_opt.and_then(|s| {
                    let trimmed = s.trim().to_owned();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed)
                    }
                });
                index
                    .set_favorite_image_folder(&id, normalized)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
            }
            let is_fav = index.is_favorite(&id);
            let folder = index.favorite_folder_of(&id);
            let to_trash = if is_fav {
                Vec::new()
            } else {
                index.prune_orphan_preset_uploads(std::slice::from_ref(&id))
            };
            let removed = !to_trash.is_empty();
            let trash_paths = to_trash.into_iter().map(|(_, path)| path).collect();
            Ok(MutationOutcome::Commit {
                result: Some((is_fav, folder, removed)),
                trash_paths,
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(Some((favorite, favorite_folder_id, removed))) => Json(serde_json::json!({
            "ok": true,
            "favorite": favorite,
            "favorite_folder_id": favorite_folder_id,
            "removed": removed,
        }))
        .into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, t!("web.playground.image_not_found")),
        Err(error) => service_err_response(error),
    }
}

// ---------- 收藏文件夹与提示词/组合收藏 ----------

#[derive(Serialize)]
pub struct FavoritesMetaResponse {
    pub folders: Vec<FavoriteFolder>,
    pub presets: Vec<FavoritePreset>,
    /// 组合预设引用到的、但未必在单图收藏列表中的图片（避免前端缺图）。
    pub preset_images: Vec<ImageDto>,
}

pub async fn list_favorites_meta(State(state): State<AppState>) -> Response {
    let home = state.core.config_home();
    let index = match state.image_playground.index_snapshot(&home).await {
        Ok(index) => index,
        Err(error) => return service_err_response(error),
    };
    let mut seen = std::collections::HashSet::new();
    let mut preset_images = Vec::new();
    for preset in &index.favorite_presets {
        for img_id in &preset.image_ids {
            if seen.insert(img_id.clone())
                && let Some(img) = index.images.get(img_id)
            {
                preset_images.push(ImageDto::from_stored(
                    img,
                    index.is_favorite(img_id),
                    index.favorite_folder_of(img_id),
                ));
            }
        }
    }
    Json(FavoritesMetaResponse {
        folders: index.favorite_folders.clone(),
        presets: index.favorite_presets.clone(),
        preset_images,
    })
    .into_response()
}

#[derive(Deserialize)]
pub struct FolderNameBody {
    pub name: String,
}

pub async fn create_favorite_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<FolderNameBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let name = body.name.trim().to_owned();
    if name.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            t!("web.playground.folder_name_empty"),
        );
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let now = store::now_ms();
            let folder = FavoriteFolder {
                id: store::new_id(),
                name,
                created_at_ms: now,
                updated_at_ms: now,
            };
            index.favorite_folders.push(folder.clone());
            Ok(MutationOutcome::Commit {
                result: folder,
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(folder) => Json(folder).into_response(),
        Err(error) => service_err_response(error),
    }
}

pub async fn rename_favorite_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<FolderNameBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let name = body.name.trim().to_owned();
    if name.is_empty() {
        return err_response(
            StatusCode::BAD_REQUEST,
            t!("web.playground.folder_name_empty"),
        );
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let Some(folder) = index.favorite_folders.iter_mut().find(|f| f.id == id) else {
                return Ok(MutationOutcome::Unchanged(None));
            };
            folder.name = name;
            folder.updated_at_ms = store::now_ms();
            let updated = folder.clone();
            Ok(MutationOutcome::Commit {
                result: Some(updated),
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(Some(folder)) => Json(folder).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, t!("web.playground.folder_not_found")),
        Err(error) => service_err_response(error),
    }
}

pub async fn delete_favorite_folder(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            if !index.remove_favorite_folder(&id) {
                return Ok(MutationOutcome::Unchanged(false));
            }
            Ok(MutationOutcome::Commit {
                result: true,
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => err_response(StatusCode::NOT_FOUND, t!("web.playground.folder_not_found")),
        Err(error) => service_err_response(error),
    }
}

#[derive(Deserialize)]
pub struct CreatePresetBody {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub image_ids: Vec<String>,
    #[serde(default)]
    pub source_uploads: Vec<UploadRefInput>,
    pub folder_id: Option<String>,
}

pub async fn create_favorite_preset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreatePresetBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let prompt = body.prompt.trim().to_owned();
    let title = body.title.trim().to_owned();
    if prompt.is_empty() && body.image_ids.is_empty() && body.source_uploads.is_empty() {
        return err_response(StatusCode::BAD_REQUEST, t!("web.playground.preset_empty"));
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, dir, index, pending| {
            let folder_id = body.folder_id.and_then(|s| {
                let t = s.trim().to_owned();
                if t.is_empty() { None } else { Some(t) }
            });
            if let Some(ref fid) = folder_id
                && !index.has_favorite_folder(fid)
            {
                return Err(ServiceError::BadRequest(
                    t!("web.playground.target_folder_not_found").into_owned(),
                ));
            }
            let mut deduped_ids = Vec::new();
            for img_id in body.image_ids {
                if index.images.contains_key(&img_id) && !deduped_ids.contains(&img_id) {
                    deduped_ids.push(img_id);
                }
            }
            // 先校验全部待晋升的临时上传图，避免中途失败留下孤立收藏文件。
            let mut prepared_uploads = Vec::with_capacity(body.source_uploads.len());
            for up_ref in body.source_uploads {
                if !is_safe_upload_id(&up_ref.upload_id) {
                    return Err(ServiceError::BadRequest(
                        t!("web.playground.invalid_upload_id").into_owned(),
                    ));
                }
                let path = dir.join("uploads").join(&up_ref.upload_id);
                let raw = std::fs::read(&path).map_err(|e| {
                    ServiceError::BadRequest(
                        t!(
                            "web.playground.temp_ref_read_failed",
                            id = up_ref.upload_id,
                            error = e
                        )
                        .into_owned(),
                    )
                })?;
                let meta = codec::inspect_image(&raw, None)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                let filename = up_ref
                    .filename
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&up_ref.upload_id)
                    .to_owned();
                prepared_uploads.push((filename, raw, meta));
            }

            if prompt.is_empty() && deduped_ids.is_empty() && prepared_uploads.is_empty() {
                return Err(ServiceError::BadRequest(
                    t!("web.playground.preset_valid_empty").into_owned(),
                ));
            }

            let now = store::now_ms();
            for (filename, raw, meta) in prepared_uploads {
                let img_id = store::new_id();
                let file_path = pending
                    .favorite(dir, &img_id, &meta.extension, &raw)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                let img = StoredImage {
                    id: img_id.clone(),
                    origin: ImageOrigin::UploadedFavorite,
                    session_id: None,
                    turn_id: None,
                    created_at_ms: now,
                    model: None,
                    prompt: None,
                    revised_prompt: None,
                    width: meta.width,
                    height: meta.height,
                    format: meta.format.clone(),
                    extension: meta.extension,
                    mime_type: meta.mime_type,
                    is_animated: meta.is_animated,
                    size_bytes: raw.len() as u64,
                    original_size_bytes: raw.len() as u64,
                    original_format: meta.format,
                    file_path: file_path.to_string_lossy().into_owned(),
                    filename,
                };
                index.images.insert(img_id.clone(), img);
                deduped_ids.push(img_id);
            }

            let final_title = if !title.is_empty() {
                title
            } else if !prompt.is_empty() {
                derive_title(&prompt)
            } else {
                t!(
                    "web.playground.preset_refs_title",
                    count = deduped_ids.len()
                )
                .into_owned()
            };
            let preset = FavoritePreset {
                id: store::new_id(),
                title: final_title,
                prompt,
                image_ids: deduped_ids,
                folder_id,
                created_at_ms: now,
                updated_at_ms: now,
            };
            index.favorite_presets.insert(0, preset.clone());
            Ok(MutationOutcome::Commit {
                result: preset,
                trash_paths: Vec::new(),
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(preset) => Json(preset).into_response(),
        Err(error) => service_err_response(error),
    }
}

#[derive(Deserialize)]
pub struct PatchPresetBody {
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub image_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub folder_id: Option<Option<String>>,
}

#[derive(Serialize)]
struct PatchPresetResponse {
    #[serde(flatten)]
    preset: FavoritePreset,
    removed_image_ids: Vec<String>,
}

pub async fn patch_favorite_preset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PatchPresetBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let Some(pos) = index.favorite_presets.iter().position(|p| p.id == id) else {
                return Ok(MutationOutcome::Unchanged(None));
            };
            if let Some(ref folder_opt) = body.folder_id
                && let Some(fid) = folder_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                && !index.has_favorite_folder(fid)
            {
                return Err(ServiceError::BadRequest(
                    t!("web.playground.target_folder_not_found").into_owned(),
                ));
            }
            let next_image_ids = body.image_ids.map(|ids| {
                let mut out = Vec::new();
                for img_id in ids {
                    if index.images.contains_key(&img_id) && !out.contains(&img_id) {
                        out.push(img_id);
                    }
                }
                out
            });
            let mut removed_ids = Vec::new();
            let updated = {
                let preset = &mut index.favorite_presets[pos];
                if let Some(title) = body.title {
                    let trimmed = title.trim().to_owned();
                    if !trimmed.is_empty() {
                        preset.title = trimmed;
                    }
                }
                if let Some(prompt) = body.prompt {
                    preset.prompt = prompt.trim().to_owned();
                }
                if let Some(ids) = next_image_ids {
                    for old_id in &preset.image_ids {
                        if !ids.contains(old_id) {
                            removed_ids.push(old_id.clone());
                        }
                    }
                    preset.image_ids = ids;
                }
                if let Some(folder_opt) = body.folder_id {
                    preset.folder_id = folder_opt.and_then(|s| {
                        let t = s.trim().to_owned();
                        if t.is_empty() { None } else { Some(t) }
                    });
                }
                if preset.prompt.is_empty() && preset.image_ids.is_empty() {
                    return Err(ServiceError::BadRequest(
                        t!("web.playground.preset_empty").into_owned(),
                    ));
                }
                preset.updated_at_ms = store::now_ms();
                preset.clone()
            };
            let to_trash = index.prune_orphan_preset_uploads(&removed_ids);
            let mut removed_image_ids = Vec::with_capacity(to_trash.len());
            let mut trash_paths = Vec::with_capacity(to_trash.len());
            for (img_id, path) in to_trash {
                removed_image_ids.push(img_id);
                trash_paths.push(path);
            }
            Ok(MutationOutcome::Commit {
                result: Some(PatchPresetResponse {
                    preset: updated,
                    removed_image_ids,
                }),
                trash_paths,
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(Some(resp)) => Json(resp).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, t!("web.playground.preset_not_found")),
        Err(error) => service_err_response(error),
    }
}

pub async fn delete_favorite_preset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let Some(pos) = index.favorite_presets.iter().position(|p| p.id == id) else {
                return Ok(MutationOutcome::Unchanged(None));
            };
            let removed_preset = index.favorite_presets.remove(pos);
            let to_trash = index.prune_orphan_preset_uploads(&removed_preset.image_ids);
            let mut removed_image_ids = Vec::with_capacity(to_trash.len());
            let mut trash_paths = Vec::with_capacity(to_trash.len());
            for (img_id, path) in to_trash {
                removed_image_ids.push(img_id);
                trash_paths.push(path);
            }
            Ok(MutationOutcome::Commit {
                result: Some(removed_image_ids),
                trash_paths,
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(Some(removed_image_ids)) => Json(serde_json::json!({
            "ok": true,
            "removed_image_ids": removed_image_ids,
        }))
        .into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, t!("web.playground.preset_not_found")),
        Err(error) => service_err_response(error),
    }
}

pub async fn delete_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |_cfg, _dir, index, _pending| {
            let Some(path) = index.remove_image(&id) else {
                return Ok(MutationOutcome::Unchanged(false));
            };
            Ok(MutationOutcome::Commit {
                result: true,
                trash_paths: vec![path],
                remove_paths: Vec::new(),
            })
        })
        .await
    {
        Ok(true) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(false) => err_response(StatusCode::NOT_FOUND, t!("web.playground.image_not_found")),
        Err(error) => service_err_response(error),
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvertFormat {
    Webp,
    WebpLossless,
    Avif,
    Jpeg,
    Png,
    WebpAnimated,
    Apng,
}

#[derive(Deserialize)]
pub struct ConvertImageBody {
    pub format: ConvertFormat,
    pub quality: Option<u8>,
}

#[derive(Serialize)]
pub struct ConvertImageResponse {
    pub image: ImageDto,
    pub previous_size_bytes: u64,
    pub previous_format: String,
}

/// 将已保存的本地图片原地转换为指定格式（原子写入新文件并更新索引）。
pub async fn convert_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<ConvertImageBody>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    match state
        .image_playground
        .mutate_index(&home, move |cfg, dir, index, pending| {
            let Some(existing) = index.images.get(&id).cloned() else {
                return Ok(MutationOutcome::Unchanged(None));
            };
            if existing.format.eq_ignore_ascii_case("avif") {
                return Err(ServiceError::BadRequest(
                    t!("web.playground.avif_convert_unsupported").into_owned(),
                ));
            }
            let old_path = PathBuf::from(&existing.file_path);
            let raw_bytes = std::fs::read(&old_path).map_err(|error| {
                ServiceError::BadRequest(
                    t!("web.playground.source_read_failed", error = error).into_owned(),
                )
            })?;

            let static_q = body
                .quality
                .unwrap_or(cfg.compression.quality)
                .clamp(1, 100);
            let anim_q = body
                .quality
                .unwrap_or(cfg.compression.animated_quality)
                .clamp(1, 100);

            let transcode_cfg = if existing.is_animated {
                let anim_fmt = match body.format {
                    ConvertFormat::WebpAnimated | ConvertFormat::Webp => {
                        AnimatedOutputFormat::WebpAnimated
                    }
                    ConvertFormat::Apng | ConvertFormat::Png => AnimatedOutputFormat::Apng,
                    _ => {
                        return Err(ServiceError::BadRequest(
                            t!("web.playground.animated_convert_only").into_owned(),
                        ));
                    }
                };
                OutputCompressionConfig {
                    format: OutputCompressionFormat::Original,
                    quality: static_q,
                    animated_format: anim_fmt,
                    animated_quality: anim_q,
                }
            } else {
                let static_fmt = match body.format {
                    ConvertFormat::Webp | ConvertFormat::WebpAnimated => {
                        OutputCompressionFormat::Webp
                    }
                    ConvertFormat::WebpLossless => OutputCompressionFormat::WebpLossless,
                    ConvertFormat::Avif => OutputCompressionFormat::Avif,
                    ConvertFormat::Jpeg => OutputCompressionFormat::Jpeg,
                    ConvertFormat::Png | ConvertFormat::Apng => OutputCompressionFormat::Png,
                };
                OutputCompressionConfig {
                    format: static_fmt,
                    quality: static_q,
                    animated_format: AnimatedOutputFormat::Original,
                    animated_quality: anim_q,
                }
            };

            let encoded =
                codec::transcode_output(raw_bytes, Some(&existing.mime_type), &transcode_cfg)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
            let parent = old_path.parent().unwrap_or(dir);
            std::fs::create_dir_all(parent)
                .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
            let new_path = parent.join(format!("{id}.{}", encoded.extension));
            if new_path == old_path {
                // 原地重新编码也使用可回收的暂存目录，不在用户图片旁遗留随机文件。
                let mut tmp = crate::uploads::temporary(dir)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                tmp.write_all(&encoded.bytes)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
                tmp.persist(&new_path)
                    .map_err(|error| ServiceError::BadRequest(error.error.to_string()))?;
            } else {
                pending
                    .stage(dir, new_path.clone(), &encoded.bytes)
                    .map_err(|error| ServiceError::BadRequest(error.to_string()))?;
            }

            let previous_size_bytes = existing.size_bytes;
            let previous_format = existing.format.clone();
            let is_fav = index.is_favorite(&id);
            let folder_id = index.favorite_folder_of(&id);

            let updated_stored = {
                let entry = index.images.get_mut(&id).expect("已校验存在");
                entry.width = encoded.width;
                entry.height = encoded.height;
                entry.format = encoded.format;
                entry.extension = encoded.extension.clone();
                entry.mime_type = encoded.mime_type;
                entry.is_animated = encoded.is_animated;
                entry.size_bytes = encoded.bytes.len() as u64;
                entry.file_path = new_path.to_string_lossy().into_owned();
                entry.filename = replace_ext(&entry.filename, &encoded.extension);
                entry.clone()
            };

            let remove_paths = if new_path != old_path {
                vec![old_path]
            } else {
                Vec::new()
            };

            Ok(MutationOutcome::Commit {
                result: Some(ConvertImageResponse {
                    image: ImageDto::from_stored(&updated_stored, is_fav, folder_id),
                    previous_size_bytes,
                    previous_format,
                }),
                trash_paths: Vec::new(),
                remove_paths,
            })
        })
        .await
    {
        Ok(Some(resp)) => Json(resp).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, t!("web.playground.image_not_found")),
        Err(error) => service_err_response(error),
    }
}

pub async fn reveal_image(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    let home = state.core.config_home();
    let path = match state.image_playground.get_image(&home, &id).await {
        Ok(Some(img)) => PathBuf::from(&img.file_path),
        Ok(None) => {
            return err_response(StatusCode::NOT_FOUND, t!("web.playground.image_not_found"));
        }
        Err(error) => return service_err_response(error),
    };
    match reveal::reveal_in_file_manager(&path).await {
        Ok(()) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(error) => err_response(StatusCode::BAD_REQUEST, error.to_string()),
    }
}

#[derive(Deserialize, Default)]
pub struct FileQuery {
    pub download: Option<u8>,
    pub v: Option<String>,
}

pub async fn get_image_file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
    headers: HeaderMap,
) -> Response {
    let home = state.core.config_home();
    let record = match state.image_playground.get_image(&home, &id).await {
        Ok(Some(img)) => img,
        Ok(None) => {
            return err_response(StatusCode::NOT_FOUND, t!("web.playground.image_not_found"));
        }
        Err(error) => return service_err_response(error),
    };

    serve_image_record(&record, &query, &headers).await
}

async fn serve_image_record(
    record: &StoredImage,
    query: &FileQuery,
    headers: &HeaderMap,
) -> Response {
    let cache = if query.v.as_deref().is_some_and(|v| !v.is_empty()) {
        CachePolicy::Immutable
    } else {
        CachePolicy::Revalidate
    };
    serve_playground_file(
        std::path::Path::new(&record.file_path),
        headers,
        MediaServeOptions {
            mime: &record.mime_type,
            filename: Some(&record.filename),
            download: query.download == Some(1),
            cache,
        },
    )
    .await
}

pub async fn get_upload_file(
    State(state): State<AppState>,
    Path(upload_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if !is_safe_upload_id(&upload_id) {
        return err_response(
            StatusCode::BAD_REQUEST,
            t!("web.playground.invalid_filename"),
        );
    }
    let home = state.core.config_home();
    let dir = match state.image_playground.storage_dir(&home).await {
        Ok(dir) => dir,
        Err(error) => return service_err_response(error),
    };
    let path = dir.join("uploads").join(&upload_id);
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        _ => "application/octet-stream",
    };
    serve_playground_file(
        &path,
        &headers,
        MediaServeOptions {
            mime,
            filename: Some(&upload_id),
            download: false,
            cache: CachePolicy::Immutable,
        },
    )
    .await
}

/// 严格校验单段文件名，防止路径穿越。
fn is_safe_upload_id(upload_id: &str) -> bool {
    !upload_id.is_empty()
        && upload_id != "."
        && !upload_id.contains('/')
        && !upload_id.contains('\\')
        && !upload_id.contains("..")
}

async fn serve_playground_file(
    path: &std::path::Path,
    headers: &HeaderMap,
    options: MediaServeOptions<'_>,
) -> Response {
    match crate::media::serve_file(path, headers, options).await {
        Ok(response) => response,
        Err(MediaFileError::NotFound) => err_response(
            StatusCode::NOT_FOUND,
            t!("web.playground.local_file_not_found"),
        ),
        Err(MediaFileError::MetadataFailed) => {
            err_response(StatusCode::NOT_FOUND, t!("web.err.file_stat"))
        }
    }
}

fn replace_ext(filename: &str, ext: &str) -> String {
    let stem = std::path::Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    format!("{stem}.{ext}")
}

fn derive_title(prompt: &str) -> String {
    let first_line = prompt.lines().next().unwrap_or(prompt).trim();
    let chars: Vec<char> = first_line.chars().collect();
    if chars.len() <= 28 {
        first_line.to_owned()
    } else {
        let prefix: String = chars.into_iter().take(28).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
mod tests {
    use axum::http::header;

    use super::*;

    fn test_record(path: &std::path::Path) -> StoredImage {
        StoredImage {
            id: "img-test".into(),
            origin: ImageOrigin::Generated,
            session_id: Some("s1".into()),
            turn_id: Some("t1".into()),
            created_at_ms: 1,
            model: Some("openai/gpt-image-1".into()),
            prompt: Some("cat".into()),
            revised_prompt: None,
            width: 32,
            height: 32,
            format: "png".into(),
            extension: "png".into(),
            mime_type: "image/png".into(),
            is_animated: false,
            size_bytes: 11,
            original_size_bytes: 11,
            original_format: "png".into(),
            file_path: path.to_string_lossy().into_owned(),
            filename: "cat.png".into(),
        }
    }

    #[tokio::test]
    async fn get_image_file_supports_versioned_immutable_and_etag_304() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("cat.png");
        std::fs::write(&file_path, b"hello-image").unwrap();
        let record = test_record(&file_path);

        // 带 ?v= 参数时返回 immutable 强缓存头。
        let versioned = serve_image_record(
            &record,
            &FileQuery {
                download: None,
                v: Some("png-11".into()),
            },
            &HeaderMap::new(),
        )
        .await;
        assert_eq!(versioned.status(), StatusCode::OK);
        assert_eq!(
            versioned.headers()[header::CACHE_CONTROL],
            crate::media::IMMUTABLE_CACHE_CONTROL
        );

        // 不带版本参数时返回 ETag；携带匹配 If-None-Match 时返回 304 Not Modified。
        let unversioned =
            serve_image_record(&record, &FileQuery::default(), &HeaderMap::new()).await;
        assert_eq!(unversioned.status(), StatusCode::OK);
        assert_eq!(
            unversioned.headers()[header::CACHE_CONTROL],
            crate::media::REVALIDATE_CACHE_CONTROL
        );
        let etag = unversioned.headers()[header::ETAG]
            .to_str()
            .unwrap()
            .to_owned();

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let cached = serve_image_record(&record, &FileQuery::default(), &req_headers).await;
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
    }
}

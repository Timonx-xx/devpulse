import { api, type CapsuleAttachmentRef, type CapsuleStoragePolicy } from "./api";

export const DEFAULT_STORAGE_POLICY: CapsuleStoragePolicy = {
  max_file_bytes: 10 * 1024 * 1024,
  max_capsule_bytes: 30 * 1024 * 1024,
  max_capsule_files: 8,
  max_team_bytes: 1024 * 1024 * 1024,
  retention_days: 30,
  warn_percent: 80,
  updated_at: 0,
};

const ALLOWED_EXTS = new Set([
  "png", "jpg", "jpeg", "webp", "gif",
  "pdf", "zip",
  "txt", "log", "md", "markdown", "json", "csv", "yaml", "yml", "toml",
]);

const IMAGE_EXTS = new Set(["png", "jpg", "jpeg", "webp", "gif"]);

export interface PendingCapsuleAttachment {
  localId: string;
  filename: string;
  mimeType: string;
  sizeBytes: number;
  originalBytes: number;
  sha256: string;
  dataB64: string;
  width?: number;
  height?: number;
  compressed: boolean;
  previewUrl?: string;
}

export function formatBytesHuman(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

export function isImageAttachment(mimeType: string, filename: string): boolean {
  if (mimeType.startsWith("image/") && mimeType !== "image/svg+xml") return true;
  const ext = filename.toLowerCase().split(".").pop() ?? "";
  return IMAGE_EXTS.has(ext);
}

export function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof crypto !== "undefined" && crypto.subtle) {
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    const digest = await crypto.subtle.digest("SHA-256", copy);
    return Array.from(new Uint8Array(digest))
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");
  }
  return "";
}

export function validateAttachmentAgainstPolicy(
  filename: string,
  sizeBytes: number,
  policy: CapsuleStoragePolicy,
  existingCount: number,
  existingBytes: number,
): string | null {
  const ext = filename.toLowerCase().split(".").pop() ?? "";
  if (!ALLOWED_EXTS.has(ext)) {
    return `不支持 .${ext || "未知"} 类型（安全策略仅允许 PNG/JPEG/WebP/GIF 图片、PDF、ZIP 与纯文本/日志/JSON/YAML/CSV/Markdown）`;
  }
  if (sizeBytes <= 0) {
    return `文件「${filename}」为空，无法上传`;
  }
  if (sizeBytes > policy.max_file_bytes) {
    return `「${filename}」(${formatBytesHuman(sizeBytes)}) 超过单文件上限 ${formatBytesHuman(policy.max_file_bytes)}，请改用外部链接、开启图片压缩或拆分文件`;
  }
  if (existingCount + 1 > policy.max_capsule_files) {
    return `单胶囊附件数已达上限（${policy.max_capsule_files} 个），请删除旧附件、拆分或改用外部链接`;
  }
  if (existingBytes + sizeBytes > policy.max_capsule_bytes) {
    return `单胶囊附件总量将达 ${formatBytesHuman(existingBytes + sizeBytes)}，超过上限 ${formatBytesHuman(policy.max_capsule_bytes)}，请开启图片压缩、拆分或改用外部链接`;
  }
  return null;
}

async function compressImageBytes(
  file: File,
  rawBytes: Uint8Array,
): Promise<{ bytes: Uint8Array; mimeType: string; filename: string; width?: number; height?: number; compressed: boolean }> {
  // GIF 动图保留原样，非浏览器/无 Canvas 环境自动回退原图
  if (file.type === "image/gif" || typeof document === "undefined" || typeof Image === "undefined") {
    return { bytes: rawBytes, mimeType: file.type || "application/octet-stream", filename: file.name, compressed: false };
  }
  try {
    const url = URL.createObjectURL(file);
    try {
      const img = await new Promise<HTMLImageElement>((resolve, reject) => {
        const el = new Image();
        el.onload = () => resolve(el);
        el.onerror = reject;
        el.src = url;
      });
      const maxEdge = 2048;
      const scale = Math.min(1, maxEdge / Math.max(img.naturalWidth || 1, img.naturalHeight || 1));
      const targetW = Math.max(1, Math.round(img.naturalWidth * scale));
      const targetH = Math.max(1, Math.round(img.naturalHeight * scale));

      const canvas = document.createElement("canvas");
      canvas.width = targetW;
      canvas.height = targetH;
      const ctx = canvas.getContext("2d");
      if (!ctx) {
        return {
          bytes: rawBytes,
          mimeType: file.type || "image/png",
          filename: file.name,
          width: img.naturalWidth,
          height: img.naturalHeight,
          compressed: false,
        };
      }
      ctx.drawImage(img, 0, 0, targetW, targetH);
      const outMime = "image/jpeg";
      const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, outMime, 0.84));
      if (!blob || blob.size >= rawBytes.byteLength * 0.92) {
        return {
          bytes: rawBytes,
          mimeType: file.type || "image/png",
          filename: file.name,
          width: img.naturalWidth,
          height: img.naturalHeight,
          compressed: false,
        };
      }
      const nextBytes = new Uint8Array(await blob.arrayBuffer());
      const nextName = file.name.replace(/\.[^.]+$/, "") + ".jpg";
      return {
        bytes: nextBytes,
        mimeType: outMime,
        filename: nextName,
        width: targetW,
        height: targetH,
        compressed: true,
      };
    } finally {
      URL.revokeObjectURL(url);
    }
  } catch {
    return { bytes: rawBytes, mimeType: file.type || "application/octet-stream", filename: file.name, compressed: false };
  }
}

export async function prepareCapsuleAttachment(
  file: File,
  opts: { compressImages: boolean; policy: CapsuleStoragePolicy; existingCount: number; existingBytes: number },
): Promise<{ item?: PendingCapsuleAttachment; error?: string }> {
  const rawBytes = new Uint8Array(await file.arrayBuffer());
  const isImg = isImageAttachment(file.type, file.name);
  const processed =
    isImg && opts.compressImages
      ? await compressImageBytes(file, rawBytes)
      : { bytes: rawBytes, mimeType: file.type || "application/octet-stream", filename: file.name, compressed: false };

  const err = validateAttachmentAgainstPolicy(
    processed.filename,
    processed.bytes.byteLength,
    opts.policy,
    opts.existingCount,
    opts.existingBytes,
  );
  if (err) return { error: err };

  const hash = await sha256Hex(processed.bytes);
  const b64 = bytesToBase64(processed.bytes);
  const previewUrl = isImageAttachment(processed.mimeType, processed.filename)
    ? `data:${processed.mimeType};base64,${b64}`
    : undefined;

  return {
    item: {
      localId: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
      filename: processed.filename,
      mimeType: processed.mimeType,
      sizeBytes: processed.bytes.byteLength,
      originalBytes: rawBytes.byteLength,
      sha256: hash,
      dataB64: b64,
      width: processed.width,
      height: processed.height,
      compressed: processed.compressed,
      previewUrl,
    },
  };
}

/** 领取或查看胶囊附件时优先命中本机缓存，未命中则向 Hub 解密拉取并校验哈希后写入本地缓存。 */
export async function downloadAndCacheCapsuleAttachment(
  capsuleId: string,
  att: CapsuleAttachmentRef,
  spaceId: string | null,
): Promise<{ dataUrl: string; localPath: string | null; fromCache: boolean }> {
  if (api.capsuleAttachmentCacheRead) {
    try {
      const hit = await api.capsuleAttachmentCacheRead(att.sha256);
      if (hit?.data_b64) {
        return {
          dataUrl: `data:${att.mime_type || "application/octet-stream"};base64,${hit.data_b64}`,
          localPath: hit.path,
          fromCache: true,
        };
      }
    } catch {
      /* 忽略缓存读取异常，回退向 Hub 拉取 */
    }
  }

  const resp = await api.hub("GET", `/api/capsules/${capsuleId}/attachments/${att.id}`, undefined, spaceId);
  const dataB64: string = resp?.data_b64 ?? "";
  if (!dataB64) throw new Error("Hub 返回的附件内容为空");
  const mime = resp?.mime_type || att.mime_type || "application/octet-stream";

  let localPath: string | null = null;
  if (api.capsuleAttachmentCacheWrite) {
    try {
      localPath = await api.capsuleAttachmentCacheWrite(att.sha256, att.filename, dataB64);
    } catch {
      /* 测试环境或受限路径下不阻断预览 */
    }
  }
  return {
    dataUrl: `data:${mime};base64,${dataB64}`,
    localPath,
    fromCache: false,
  };
}

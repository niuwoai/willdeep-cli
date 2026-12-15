import { useEffect, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";

export type TaskFile = {
  id: string; kind: "file"; task: string; name: string; version: number;
  size: number; created: number; intermediate: boolean;
  preview: "text" | "pdf" | "image" | "audio" | "download";
};

const mediaTypes: Record<string, string> = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp",
  wav: "audio/wav", mp3: "audio/mpeg", m4a: "audio/mp4", ogg: "audio/ogg",
};

async function previewFile(url: string, entry: TaskFile, signal: AbortSignal) {
  const response = await fetch(url, { signal, mode: "same-origin", redirect: "error", cache: "no-store" });
  if (!response.ok) throw new Error("File unavailable");
  const data = await response.arrayBuffer();
  signal.throwIfAborted();
  if (data.byteLength !== entry.size) throw new Error("Incomplete artifact");
  if (entry.preview === "text") {
    return new TextDecoder().decode(data.slice(0, 256 * 1024));
  }
  if (entry.preview === "pdf") {
    const { readComposerPdf } = await import("./composerFileUploadPdf");
    return readComposerPdf(new Uint8Array(data), signal);
  }
  const type = mediaTypes[entry.name.split(".").at(-1)!.toLowerCase()];
  if (!type) throw new Error("Unsupported file");
  return new Blob([data], { type });
}

function LocalMedia({ entry, data, failed }: { entry: TaskFile; data: Blob; failed: string }) {
  const image = useRef<HTMLImageElement>(null);
  const audio = useRef<HTMLAudioElement>(null);
  const [error, setError] = useState(false);
  useEffect(() => {
    const node = image.current ?? audio.current;
    if (!node) return;
    const url = URL.createObjectURL(data);
    node.src = url;
    return () => { node.removeAttribute("src"); URL.revokeObjectURL(url); };
  }, [data]);
  if (error) return <p role="alert">{failed}</p>;
  return entry.preview === "image"
    ? <img ref={image} alt={entry.name} onError={() => setError(true)} />
    : <audio aria-label={entry.name} ref={audio} controls onError={() => setError(true)} />;
}

type Props = {
  entry: TaskFile; url: string;
  t: { loading: string; failed: string; truncated: string; textOnly: string };
};

export function TaskFilePreview({ entry, url, t }: Props) {
  const query = useQuery({
    queryKey: ["session-artifact-preview", url], queryFn: ({ signal }) => previewFile(url, entry, signal),
    retry: false, gcTime: 0, refetchOnWindowFocus: false,
  });
  if (query.isError) return <p role="alert">{t.failed}</p>;
  if (query.isPending) return <p role="status">{t.loading}</p>;
  // Untrusted text (including HTML) stays literal. PDFs reuse the isolated text
  // extraction worker. No same-origin embeds, navigation or active documents.
  if (typeof query.data === "string") return <div className="session-artifact-document">
    {entry.preview === "pdf" && <small>{t.textOnly}</small>}
    {entry.preview === "text" && entry.size > 256 * 1024 && <small>{t.truncated}</small>}
    <pre>{query.data}</pre>
  </div>;
  return <LocalMedia entry={entry} data={query.data} failed={t.failed} />;
}

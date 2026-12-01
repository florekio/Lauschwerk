import { invoke } from "@tauri-apps/api/core";

export type Source = "app" | "mic";

export interface Segment {
  id: number;
  source: Source;
  startMs: number;
  endMs: number;
  text: string;
  speaker: string;
}

export interface Meeting {
  id: string;
  title: string;
  startedAt: number;
  durationMs: number;
  target: string;
  recording: boolean;
  /** Transcribed from a file instead of recorded live. */
  imported?: boolean;
  diarized: boolean;
  speakers: Record<string, string>;
  segments: Segment[];
}

export interface MeetingSummary {
  id: string;
  title: string;
  startedAt: number;
  durationMs: number;
  target: string;
  recording: boolean;
  segmentCount: number;
  preview: string;
}

export interface Status {
  permissions: { screenRecording: boolean; microphone: boolean };
  asrReady: boolean;
  diarizerReady: boolean;
  activeMeeting: string | null;
}

export interface AppInfo {
  pid: number;
  name: string;
  bundleId: string;
}

export type Target = { kind: "app"; pid: number; name: string } | { kind: "system" };

export type LauschwerkEvent =
  | { type: "segment"; segment: Segment }
  | { type: "level"; source: Source; level: number }
  | { type: "error"; message: string };

export interface ModelProgress {
  key: string;
  done: number;
  total: number;
}

export const api = {
  status: () => invoke<Status>("get_status"),
  requestPermissions: () => invoke("request_permissions"),
  openPrivacySettings: () => invoke("open_privacy_settings"),
  listApps: () => invoke<AppInfo[]>("list_apps"),
  downloadModel: (key: string) => invoke("download_model", { key }),
  startMeeting: (target: Target, title: string) => invoke<Meeting>("start_meeting", { target, title }),
  importAudio: (path: string) => invoke<Meeting>("import_audio", { path }),
  stopMeeting: () => invoke<Meeting>("stop_meeting"),
  listMeetings: (query = "") => invoke<MeetingSummary[]>("list_meetings", { query }),
  getMeeting: (id: string) => invoke<Meeting>("get_meeting", { id }),
  renameSpeaker: (id: string, speaker: string, name: string) =>
    invoke<Meeting>("rename_speaker", { id, speaker, name }),
  renameMeeting: (id: string, title: string) => invoke<Meeting>("rename_meeting", { id, title }),
  deleteMeeting: (id: string) => invoke("delete_meeting", { id }),
};

export function clock(ms: number): string {
  const total = Math.floor(ms / 1000);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}

export function dateLabel(unixSeconds: number): string {
  return new Date(unixSeconds * 1000).toLocaleString(undefined, {
    dateStyle: "medium",
    timeStyle: "short",
  });
}

export interface Turn {
  speaker: string;
  startMs: number;
  segments: Segment[];
}

/** Groups consecutive segments of the same speaker into one turn. */
export function turns(segments: Segment[]): Turn[] {
  const out: Turn[] = [];
  for (const segment of [...segments].sort((a, b) => a.startMs - b.startMs)) {
    const last = out[out.length - 1];
    if (last && last.speaker === segment.speaker) last.segments.push(segment);
    else out.push({ speaker: segment.speaker, startMs: segment.startMs, segments: [segment] });
  }
  return out;
}

export function toMarkdown(meeting: Meeting): string {
  const lines = [
    `# ${meeting.title}`,
    "",
    `${dateLabel(meeting.startedAt)} · ${clock(meeting.durationMs)} · ${meeting.target}`,
    "",
  ];
  for (const turn of turns(meeting.segments)) {
    const name = meeting.speakers[turn.speaker] ?? turn.speaker;
    const text = turn.segments.map((s) => s.text).join(" ");
    lines.push(`**${name}** (${clock(turn.startMs)}): ${text}`, "");
  }
  return lines.join("\n");
}

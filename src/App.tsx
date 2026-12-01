import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  clock,
  dateLabel,
  toMarkdown,
  turns,
  type AppInfo,
  type LauschwerkEvent,
  type Meeting,
  type MeetingSummary,
  type ModelProgress,
  type Status,
  type Target,
} from "./api";
import "./App.css";

const message = (error: unknown) => (typeof error === "string" ? error : String(error));

export default function App() {
  const [status, setStatus] = useState<Status | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(() => {
    api.status().then(setStatus).catch((e) => setError(message(e)));
  }, []);

  useEffect(() => {
    refresh();
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [refresh]);

  // Reopen a recording that is still running (e.g. after a webview reload).
  useEffect(() => {
    if (status?.activeMeeting && !openId) setOpenId(status.activeMeeting);
  }, [status?.activeMeeting]);

  return (
    <div className="app">
      {error && (
        <div className="banner" role="alert">
          <span>{error}</span>
          <button className="ghost" onClick={() => setError(null)}>
            Dismiss
          </button>
        </div>
      )}
      {openId ? (
        <MeetingView
          key={openId}
          id={openId}
          onClose={() => {
            setOpenId(null);
            refresh();
          }}
          onError={setError}
        />
      ) : (
        <Home status={status} refresh={refresh} onOpen={setOpenId} onError={setError} />
      )}
    </div>
  );
}

/** What macOS can decode. Ogg, Opus and WebM are not among it. */
const AUDIO_EXTENSIONS = ["wav", "mp3", "m4a", "aac", "aif", "aiff", "caf", "flac", "mp4", "m4v", "mov"];

function Home(props: {
  status: Status | null;
  refresh: () => void;
  onOpen: (id: string) => void;
  onError: (message: string) => void;
}) {
  const { status, refresh, onOpen, onError } = props;
  const [meetings, setMeetings] = useState<MeetingSummary[] | null>(null);
  const [query, setQuery] = useState("");
  const [hasMeetings, setHasMeetings] = useState(false);

  // Search runs over the full transcripts in the backend; wait for a pause in typing.
  useEffect(() => {
    let stale = false;
    const timer = setTimeout(
      () =>
        api
          .listMeetings(query)
          .then((found) => {
            if (stale) return;
            setMeetings(found);
            if (!query.trim()) setHasMeetings(found.length > 0);
          })
          .catch((e) => onError(message(e))),
      query ? 150 : 0,
    );
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [query]);

  const ready = status?.permissions.screenRecording && status.asrReady;

  const importFile = async () => {
    try {
      const path = await open({
        title: "Transcribe an audio or video file",
        multiple: false,
        filters: [{ name: "Audio and video", extensions: AUDIO_EXTENSIONS }],
      });
      if (path) onOpen((await api.importAudio(path)).id);
    } catch (e) {
      onError(message(e));
    }
  };

  return (
    <main className="home">
      <header className="masthead">
        <h1>Lauschwerk</h1>
        <p>Meeting transcripts that never leave your Mac.</p>
      </header>

      {status && <Setup status={status} refresh={refresh} onError={onError} />}
      {ready && <NewRecording onStarted={(meeting) => onOpen(meeting.id)} onError={onError} />}

      <section>
        <div className="section-head">
          <h2>Meetings</h2>
          {hasMeetings && (
            <input
              type="search"
              className="search"
              placeholder="Search titles and transcripts"
              aria-label="Search meetings"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              onKeyDown={(e) => e.key === "Escape" && setQuery("")}
            />
          )}
          {status?.asrReady && <button onClick={importFile}>Transcribe a file…</button>}
        </div>
        {meetings === null ? null : meetings.length === 0 ? (
          <p className="muted">{query.trim() ? `No meeting matches “${query.trim()}”.` : "Nothing recorded yet."}</p>
        ) : (
          <ul className="meetings">
            {meetings.map((meeting) => (
              <li key={meeting.id}>
                <button className="meeting-row" onClick={() => onOpen(meeting.id)}>
                  <span className="meeting-title">
                    <Marked text={meeting.title} query={query} />
                  </span>
                  <span className="muted">
                    {dateLabel(meeting.startedAt)} · {clock(meeting.durationMs)} · {meeting.target}
                  </span>
                  {meeting.preview && (
                    <span className="preview">
                      <Marked text={meeting.preview} query={query} />
                    </span>
                  )}
                </button>
              </li>
            ))}
          </ul>
        )}
      </section>
    </main>
  );
}

/** Renders text with every occurrence of the query's words highlighted. */
function Marked(props: { text: string; query: string }) {
  const words = props.query.split(/\s+/).filter(Boolean);
  if (words.length === 0) return <>{props.text}</>;
  const escaped = words.map((word) => word.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
  // split() with a capture group puts the matches at the odd positions.
  const parts = props.text.split(new RegExp(`(${escaped.join("|")})`, "gi"));
  return <>{parts.map((part, index) => (index % 2 ? <mark key={index}>{part}</mark> : part))}</>;
}

function Setup(props: { status: Status; refresh: () => void; onError: (message: string) => void }) {
  const { status, refresh, onError } = props;
  const [progress, setProgress] = useState<Record<string, number>>({});

  useEffect(() => {
    const unlisten = listen<ModelProgress>("lauschwerk-model-progress", ({ payload }) =>
      setProgress((current) => ({ ...current, [payload.key]: payload.done / payload.total })),
    );
    return () => void unlisten.then((stop) => stop());
  }, []);

  const download = async (key: string) => {
    setProgress((current) => ({ ...current, [key]: 0 }));
    try {
      await api.downloadModel(key);
    } catch (e) {
      onError(message(e));
    }
    setProgress(({ [key]: _, ...rest }) => rest);
    refresh();
  };

  const modelStep = (key: string, title: string, detail: string) => (
    <div className="step" key={key}>
      <div>
        <strong>{title}</strong>
        <p className="muted">{detail}</p>
      </div>
      {key in progress ? (
        <progress value={progress[key]} max={1} aria-label={`Downloading ${title}`} />
      ) : (
        <button onClick={() => download(key)}>Download</button>
      )}
    </div>
  );

  const steps = [];
  if (!status.permissions.screenRecording || !status.permissions.microphone) {
    steps.push(
      <div className="step" key="permissions">
        <div>
          <strong>Allow audio capture</strong>
          <p className="muted">
            Lauschwerk needs “Screen &amp; System Audio Recording” to hear the meeting app
            {status.permissions.microphone ? "" : " and the microphone to hear you"}. Only audio is used. Restart Lauschwerk
            after granting it.
          </p>
        </div>
        <button
          onClick={async () => {
            await api.requestPermissions().catch(() => undefined);
            await api.openPrivacySettings().catch((e) => onError(message(e)));
            refresh();
          }}
        >
          Open settings
        </button>
      </div>,
    );
  }
  if (!status.asrReady) {
    steps.push(modelStep("asr", "Speech recognition model", "Parakeet Ultra, 25 languages, 740 MB."));
  }
  if (!status.diarizerReady) {
    steps.push(
      modelStep("diarizer", "Speaker detection model", "Optional. Tells remote speakers apart after the meeting, 139 MB."),
    );
  }
  if (steps.length === 0) return null;
  return (
    <section className="card">
      <h2>Setup</h2>
      {steps}
    </section>
  );
}

function NewRecording(props: { onStarted: (meeting: Meeting) => void; onError: (message: string) => void }) {
  const [apps, setApps] = useState<AppInfo[]>([]);
  const [choice, setChoice] = useState("system");
  const [title, setTitle] = useState("");
  const [starting, setStarting] = useState(false);

  const loadApps = useCallback(() => {
    api.listApps().then(setApps).catch((e) => props.onError(message(e)));
  }, []);
  useEffect(loadApps, [loadApps]);

  const start = async () => {
    const app = apps.find((candidate) => String(candidate.pid) === choice);
    const target: Target = app ? { kind: "app", pid: app.pid, name: app.name } : { kind: "system" };
    setStarting(true);
    try {
      props.onStarted(await api.startMeeting(target, title));
    } catch (e) {
      props.onError(message(e));
      setStarting(false);
    }
  };

  return (
    <section className="card">
      <h2>New recording</h2>
      <div className="form">
        <label>
          Listen to
          <select value={choice} onChange={(e) => setChoice(e.target.value)} onFocus={loadApps}>
            <option value="system">All system audio</option>
            {apps.map((app) => (
              <option key={app.pid} value={app.pid}>
                {app.name}
              </option>
            ))}
          </select>
        </label>
        <label>
          Title
          <input value={title} onChange={(e) => setTitle(e.target.value)} placeholder="Optional" />
        </label>
        <button className="primary" onClick={start} disabled={starting}>
          {starting ? "Starting…" : "Start recording"}
        </button>
      </div>
      <p className="muted">
        Your microphone is recorded as “Me”. Use headphones so the others are not picked up twice, and tell
        participants they are being transcribed.
      </p>
    </section>
  );
}

const PHASES: Record<string, string> = {
  transcribing: "Finishing transcription…",
  diarizing: "Detecting speakers…",
};

function MeetingView(props: { id: string; onClose: () => void; onError: (message: string) => void }) {
  const { id, onClose, onError } = props;
  const [meeting, setMeeting] = useState<Meeting | null>(null);
  const [levels, setLevels] = useState({ app: 0, mic: 0 });
  const [phase, setPhase] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now());
  const [copied, setCopied] = useState(false);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const bottom = useRef<HTMLDivElement>(null);
  const follow = useRef(true);

  useEffect(() => {
    api.getMeeting(id).then(setMeeting).catch((e) => onError(message(e)));
  }, [id]);

  const recording = meeting?.recording ?? false;

  useEffect(() => {
    if (!recording) return;
    const events = listen<LauschwerkEvent>("lauschwerk-event", ({ payload }) => {
      if (payload.type === "segment") {
        setMeeting((current) =>
          current && !current.segments.some((s) => s.id === payload.segment.id)
            ? { ...current, segments: [...current.segments, payload.segment] }
            : current,
        );
      } else if (payload.type === "level") {
        setLevels((current) => ({ ...current, [payload.source]: payload.level }));
      } else {
        onError(payload.message);
      }
    });
    const phases = listen<string>("lauschwerk-phase", ({ payload }) => {
      if (payload !== "done") return setPhase(payload);
      // A file finishes on its own, without Stop being pressed.
      setPhase(null);
      api.getMeeting(id).then(setMeeting).catch((e) => onError(message(e)));
    });
    const timer = setInterval(() => setNow(Date.now()), 500);
    return () => {
      void events.then((stop) => stop());
      void phases.then((stop) => stop());
      clearInterval(timer);
    };
  }, [recording]);

  useEffect(() => {
    if (recording && follow.current) bottom.current?.scrollIntoView({ block: "end" });
  }, [meeting?.segments.length]);

  if (!meeting) return <main className="meeting muted">Loading…</main>;

  const stop = async () => {
    setPhase("transcribing");
    try {
      setMeeting(await api.stopMeeting());
    } catch (e) {
      onError(message(e));
    }
    setPhase(null);
  };

  const copy = async () => {
    const text = toMarkdown(meeting);
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const area = document.createElement("textarea");
      area.value = text;
      document.body.appendChild(area);
      area.select();
      document.execCommand("copy");
      area.remove();
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1500);
  };

  const rename = (speaker: string, name: string) =>
    api.renameSpeaker(meeting.id, speaker, name).then(setMeeting).catch((e) => onError(message(e)));

  const retitle = (title: string) =>
    api.renameMeeting(meeting.id, title).then(setMeeting).catch((e) => onError(message(e)));

  const remove = () => {
    // The webview has no native confirm dialog, so the button asks twice instead.
    if (!confirmDelete) {
      setConfirmDelete(true);
      setTimeout(() => setConfirmDelete(false), 4000);
      return;
    }
    api.deleteMeeting(meeting.id).then(onClose).catch((e) => onError(message(e)));
  };

  const used = [...new Set(meeting.segments.map((s) => s.speaker))].sort();
  const importing = recording && meeting.imported === true;
  const transcribedMs = meeting.segments.reduce((end, s) => Math.max(end, s.endMs), 0);
  const elapsed = recording ? Math.max(0, now - meeting.startedAt * 1000) : meeting.durationMs;

  return (
    <main className="meeting">
      <header className="meeting-head">
        <button className="ghost" onClick={onClose} disabled={phase !== null}>
          ← Meetings
        </button>
        <div className="meeting-meta">
          {recording ? (
            <h1>{meeting.title}</h1>
          ) : (
            <Editable value={meeting.title} label="Meeting title" className="title-edit" onSave={retitle} />
          )}
          <span className="muted">
            {dateLabel(meeting.startedAt)} · {meeting.target}
          </span>
        </div>
        {recording ? (
          <div className="live">
            {importing ? (
              <span className="timer">
                {clock(transcribedMs)} of {clock(meeting.durationMs)}
              </span>
            ) : (
              <>
                <Meter label="Others" level={levels.app} />
                <Meter label="Me" level={levels.mic} />
                <span className="timer">
                  <span className="dot" aria-hidden /> {clock(elapsed)}
                </span>
              </>
            )}
            <button className={importing ? "" : "danger"} onClick={stop} disabled={phase !== null}>
              {phase ? (PHASES[phase] ?? "Stopping…") : importing ? "Cancel" : "Stop"}
            </button>
          </div>
        ) : (
          <div className="actions">
            <span className="muted">{clock(elapsed)}</span>
            <button onClick={copy}>{copied ? "Copied" : "Copy Markdown"}</button>
            <button className="ghost danger-text" onClick={remove}>
              {confirmDelete ? "Really delete?" : "Delete"}
            </button>
          </div>
        )}
      </header>

      {!recording && used.length > 0 && (
        <div className="speakers">
          <span className="muted">Speakers (click to rename)</span>
          {used.map((speaker) => (
            <Editable
              key={speaker}
              value={meeting.speakers[speaker] ?? speaker}
              label="Speaker name"
              className={`chip tone-${tone(speaker)}`}
              onSave={(name) => rename(speaker, name)}
            />
          ))}
        </div>
      )}

      <div
        className="transcript"
        onScroll={(e) => {
          const el = e.currentTarget;
          follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
        }}
      >
        {meeting.segments.length === 0 && (
          <p className="muted">{importing ? "Transcribing the file…" : recording ? "Listening… text appears after each sentence." : "No speech was detected."}</p>
        )}
        {turns(meeting.segments).map((turn) => (
          <article key={turn.segments[0].id} className="turn">
            <header>
              <span className={`name tone-${tone(turn.speaker)}`}>{meeting.speakers[turn.speaker] ?? turn.speaker}</span>
              <time>{clock(turn.startMs)}</time>
            </header>
            <p>{turn.segments.map((s) => s.text).join(" ")}</p>
          </article>
        ))}
        <div ref={bottom} />
      </div>
    </main>
  );
}

function tone(speaker: string): number {
  if (speaker === "me") return 0;
  if (speaker === "others") return 1;
  return 1 + ((Number(speaker.slice(1)) || 1) % 5);
}

function Meter(props: { label: string; level: number }) {
  const width = Math.min(1, Math.sqrt(props.level)) * 100;
  return (
    <span className="meter" title={`${props.label} audio level`}>
      <span className="meter-label">{props.label}</span>
      <span className="meter-track">
        <span className="meter-fill" style={{ width: `${width}%` }} />
      </span>
    </span>
  );
}

/** Text that turns into an input when clicked; Enter saves, Escape cancels. */
function Editable(props: { value: string; label: string; className: string; onSave: (value: string) => void }) {
  const [draft, setDraft] = useState<string | null>(null);
  if (draft === null) {
    return (
      <button className={`editable ${props.className}`} onClick={() => setDraft(props.value)} title="Click to rename">
        {props.value}
      </button>
    );
  }
  const commit = () => {
    const next = draft.trim();
    if (next && next !== props.value) props.onSave(next);
    setDraft(null);
  };
  return (
    <input
      autoFocus
      className={`editable ${props.className}`}
      aria-label={props.label}
      value={draft}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === "Enter") commit();
        if (e.key === "Escape") setDraft(null);
      }}
    />
  );
}

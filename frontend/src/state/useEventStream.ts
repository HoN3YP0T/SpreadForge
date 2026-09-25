import { useEffect, useRef, useState } from "react";
import { WS_URL } from "../api/config";
import type { StreamFrame } from "../types";

const RECONNECT_BASE_MS = 1000;
const RECONNECT_MAX_MS = 15_000;
// Frames are delivered to React in batches: a busy feed can produce
// hundreds of book updates a second, and dispatching each one separately
// re-rendered the whole dashboard per event.
const FLUSH_INTERVAL_MS = 150;

export type StreamStatus = "connecting" | "open" | "closed";

export interface StreamConnection {
  status: StreamStatus;
  // Local time the last frame of any kind arrived (heartbeats included).
  lastFrameAt: number | null;
  reconnects: number;
  malformedFrames: number;
}

// Subscribes to dashboard-api's /ws/events relay. `onFrames` receives
// batches of parsed frames; `onOpen` runs on every successful (re)connect so
// the caller can re-sync its snapshot - events that happened while
// disconnected are otherwise lost. Nothing here polls a REST endpoint.
export function useEventStream(
  onFrames: (frames: StreamFrame[], receivedAt: number) => void,
  onOpen: () => void,
): StreamConnection {
  const [conn, setConn] = useState<StreamConnection>({
    status: "connecting",
    lastFrameAt: null,
    reconnects: 0,
    malformedFrames: 0,
  });
  const onFramesRef = useRef(onFrames);
  const onOpenRef = useRef(onOpen);

  useEffect(() => {
    onFramesRef.current = onFrames;
    onOpenRef.current = onOpen;
  }, [onFrames, onOpen]);

  useEffect(() => {
    let cancelled = false;
    let socket: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let attempt = 0;
    let buffer: StreamFrame[] = [];
    let malformed = 0;

    const flushTimer = setInterval(() => {
      if (buffer.length === 0) return;
      const frames = buffer;
      buffer = [];
      const now = Date.now();
      onFramesRef.current(frames, now);
      setConn((c) => ({ ...c, lastFrameAt: now, malformedFrames: malformed }));
    }, FLUSH_INTERVAL_MS);

    function scheduleReconnect() {
      const delay = Math.min(RECONNECT_MAX_MS, RECONNECT_BASE_MS * 2 ** attempt);
      attempt += 1;
      reconnectTimer = setTimeout(connect, delay * (0.5 + Math.random() * 0.5));
    }

    function connect() {
      if (cancelled) return;
      setConn((c) => ({ ...c, status: "connecting" }));
      socket = new WebSocket(WS_URL);

      socket.onopen = () => {
        if (cancelled) return;
        attempt = 0;
        setConn((c) => ({ ...c, status: "open", lastFrameAt: Date.now() }));
        onOpenRef.current();
      };

      socket.onmessage = (msg) => {
        try {
          const frame = JSON.parse(msg.data as string) as StreamFrame;
          if (frame && typeof frame === "object" && typeof frame.type === "string") {
            buffer.push(frame);
            return;
          }
        } catch {
          // fall through
        }
        malformed += 1;
      };

      socket.onclose = () => {
        if (cancelled) return;
        setConn((c) => ({ ...c, status: "closed", reconnects: c.reconnects + 1 }));
        scheduleReconnect();
      };

      socket.onerror = () => {
        socket?.close();
      };
    }

    connect();

    return () => {
      cancelled = true;
      clearInterval(flushTimer);
      if (reconnectTimer) clearTimeout(reconnectTimer);
      socket?.close();
    };
  }, []);

  return conn;
}

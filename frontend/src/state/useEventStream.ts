import { useEffect, useRef, useState } from "react";
import { WS_URL } from "../api/config";
import type { BusEvent } from "../types";

const RECONNECT_DELAY_MS = 2000;

// Subscribes once to dashboard-api's /ws/events relay and calls onEvent for
// every parsed bus event. Reconnects on drop with a fixed backoff - this is
// the dashboard's only source of live updates; nothing here polls a REST
// endpoint on a timer.
export function useEventStream(onEvent: (event: BusEvent) => void): boolean {
  const [connected, setConnected] = useState(false);
  const onEventRef = useRef(onEvent);

  useEffect(() => {
    onEventRef.current = onEvent;
  }, [onEvent]);

  useEffect(() => {
    let cancelled = false;
    let socket: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;

    function connect() {
      if (cancelled) return;
      socket = new WebSocket(WS_URL);

      socket.onopen = () => {
        if (cancelled) return;
        setConnected(true);
      };

      socket.onmessage = (msg) => {
        try {
          const event = JSON.parse(msg.data as string) as BusEvent;
          onEventRef.current(event);
        } catch {
          // malformed frame - ignore rather than crash the UI
        }
      };

      socket.onclose = () => {
        if (cancelled) return;
        setConnected(false);
        reconnectTimer = setTimeout(connect, RECONNECT_DELAY_MS);
      };

      socket.onerror = () => {
        socket?.close();
      };
    }

    connect();

    return () => {
      cancelled = true;
      if (reconnectTimer) clearTimeout(reconnectTimer);
      socket?.close();
    };
  }, []);

  return connected;
}

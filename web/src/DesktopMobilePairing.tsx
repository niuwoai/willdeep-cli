import { useState } from "react";
import { Button, Dialog, Portal, Text } from "@chakra-ui/react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Smartphone, X } from "lucide-react";
import type { Language } from "./i18n";
import { desktopMobileText } from "./desktopMobileMessages";
import "./desktopMobilePairing.css";

type Status = { enabled: boolean; connected: boolean; phone_active: boolean };
type Pairing = { status: Status; width: number; modules: boolean[] };
const STATUS_KEY = ["desktop-mobile-status"];

async function request<T>(path: string, method: "GET" | "POST"): Promise<T> {
  const response = await fetch(path, { method, cache: "no-store" });
  if (!response.ok) throw new Error(`${method} ${path}: HTTP ${response.status}`);
  return response.status === 204 ? undefined as T : await response.json() as T;
}

export function DesktopMobilePairing({ language }: { language: Language }) {
  const t = desktopMobileText(language);
  const cache = useQueryClient();
  const [open, setOpen] = useState(false);
  const [pairing, setPairing] = useState<Pairing | null>(null);
  const status = useQuery({ queryKey: STATUS_KEY, queryFn: () => request<Status | null>("/api/desktop/mobile", "GET"), enabled: open, refetchInterval: 5000, retry: false });
  const enable = useMutation({ mutationFn: () => request<Pairing>("/api/desktop/mobile/enable", "POST"), onSuccess: async (value) => { setPairing(value); await cache.invalidateQueries({ queryKey: STATUS_KEY }); } });
  const disable = useMutation({ mutationFn: () => request<void>("/api/desktop/mobile/disable", "POST"), onSuccess: async () => { setPairing(null); await cache.invalidateQueries({ queryKey: STATUS_KEY }); } });
  const current = status.data ?? pairing?.status;
  const failure = enable.error ?? disable.error ?? status.error;
  return <>
    <button type="button" className="desktop-mobile-entry" onClick={() => setOpen(true)}><Smartphone size={15} aria-hidden="true" />{t.entry}</button>
      <Dialog.Root open={open} onOpenChange={({ open: next }) => { setOpen(next); if (!next) setPairing(null); }}>
        <Portal><Dialog.Backdrop bg="var(--shadow)" /><Dialog.Positioner><Dialog.Content className="desktop-mobile-dialog" bg="var(--bg-raised)" color="var(--text)" border="1px solid" borderColor="var(--border)" borderRadius="14px" maxW="440px" w="92vw">
          <Dialog.Header>
            <Dialog.Title>{t.title}</Dialog.Title>
            <button type="button" className="desktop-mobile-close" aria-label={t.close} title={t.close} onClick={() => setOpen(false)}><X size={16} aria-hidden="true" /></button>
          </Dialog.Header>
        <Dialog.Body>
          {status.isPending && <Text>{t.loading}</Text>}
          {!status.isPending && <Text>{current === null || current === undefined ? t.unavailable : current.enabled ? t.enabled : t.inactive}{current?.connected ? ` · ${t.connected}` : ""}{current?.phone_active ? ` · ${t.phoneActive}` : ""}</Text>}
          {pairing && pairing.width > 0 && pairing.modules.length === pairing.width * pairing.width && <>
            <div className="desktop-mobile-qr" role="img" aria-label={t.title} style={{ gridTemplateColumns: `repeat(${pairing.width}, 1fr)` }}>
              {pairing.modules.map((dark, index) => <span key={index} className={dark ? "dark" : ""} />)}
            </div>
            <Text fontSize="xs" color="var(--text-dim)">{t.hint}</Text>
          </>}
          {failure && <Text role="alert" color="var(--danger-text)">{t.failed}: {failure.message}</Text>}
        </Dialog.Body>
        <Dialog.Footer><Button variant="outline" disabled={enable.isPending || disable.isPending} onClick={() => enable.mutate()}>{t.enable}</Button>
          {current?.enabled && <Button variant="ghost" disabled={enable.isPending || disable.isPending} onClick={() => disable.mutate()}>{t.disable}</Button>}
        </Dialog.Footer>
      </Dialog.Content></Dialog.Positioner></Portal>
    </Dialog.Root>
  </>;
}

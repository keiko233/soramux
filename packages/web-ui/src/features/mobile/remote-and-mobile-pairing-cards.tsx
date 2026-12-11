// SPDX-License-Identifier: AGPL-3.0-or-later

import { SshPeerMode } from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import { describeConnectError } from "../../api/errors";
import {
  subscribeBrowserToWebPush,
  useBootstrapSshPeer,
  useCreateMobilePairingInvite,
  useListPairedDevices,
  useRegisterPushSubscription,
  useRevokePairedDevice,
  useVapidPublicKey,
} from "../../api/mobile-pairing";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Switch } from "../../components/ui/switch";
import { m } from "../../paraglide/messages.js";
import {
  SettingsCard,
  SettingsCardHeader,
  SettingsTableHead,
  SettingsTableRow,
  StatusPill,
} from "../settings/settings-panel";

function computeVisualMatrix(text: string): readonly boolean[][] {
  const size = 21;
  const grid = Array.from({ length: size }, () => Array.from({ length: size }, () => false));
  const stampFinder = (originRow: number, originCol: number) => {
    for (let row = 0; row < 7; row += 1) {
      for (let col = 0; col < 7; col += 1) {
        const border = row === 0 || row === 6 || col === 0 || col === 6;
        const center = row >= 2 && row <= 4 && col >= 2 && col <= 4;
        const targetRow = grid[originRow + row];
        if (targetRow) {
          targetRow[originCol + col] = border || center;
        }
      }
    }
  };
  stampFinder(0, 0);
  stampFinder(0, size - 7);
  stampFinder(size - 7, 0);

  let hash = 2166136261;
  for (let index = 0; index < text.length; index += 1) {
    hash ^= text.codePointAt(index) ?? 0;
    hash = Math.imul(hash, 16777619);
  }
  for (let row = 0; row < size; row += 1) {
    for (let col = 0; col < size; col += 1) {
      const inFinder =
        (row < 8 && col < 8) || (row < 8 && col >= size - 8) || (row >= size - 8 && col < 8);
      if (inFinder) {
        continue;
      }
      const code = text.codePointAt((row * size + col) % Math.max(text.length, 1)) ?? 0;
      const bit = ((hash ^ Math.imul(row + 1, 73) ^ Math.imul(col + 1, 179) ^ code) & 1) === 1;
      const targetRow = grid[row];
      if (targetRow) {
        targetRow[col] = bit;
      }
    }
  }
  return grid;
}

export function RemoteAndMobilePairingCards() {
  const [sshDestination, setSshDestination] = useState("");
  const [sshAlias, setSshAlias] = useState("");
  const [sshPort, setSshPort] = useState("");
  const [sshMode, setSshMode] = useState<"tunnel" | "direct">("tunnel");
  const [remoteListenAddr, setRemoteListenAddr] = useState("");
  const [installIfMissing, setInstallIfMissing] = useState(true);

  const [deviceLabel, setDeviceLabel] = useState("Mobile PWA");
  const [copiedInvite, setCopiedInvite] = useState(false);
  const [pushStatusMsg, setPushStatusMsg] = useState<string | undefined>();

  const bootstrapSsh = useBootstrapSshPeer();
  const createInvite = useCreateMobilePairingInvite();
  const pairedDevices = useListPairedDevices();
  const revokeDevice = useRevokePairedDevice();
  const vapidKey = useVapidPublicKey();
  const registerPush = useRegisterPushSubscription();

  const inviteUrl = createInvite.data?.pairingUrl ?? "";
  const qrMatrix = useMemo(() => (inviteUrl ? computeVisualMatrix(inviteUrl) : []), [inviteUrl]);

  const onBootstrapSubmit = () => {
    const trimmed = sshDestination.trim();
    if (!trimmed) {
      return;
    }
    const parsedPort = Number.parseInt(sshPort.trim(), 10);
    bootstrapSsh.mutate({
      sshDestination: trimmed,
      sshPort: Number.isFinite(parsedPort) && parsedPort > 0 ? parsedPort : 0,
      alias: sshAlias.trim(),
      mode: sshMode === "direct" ? SshPeerMode.DIRECT_MTLS : SshPeerMode.SSH_TUNNEL,
      remotePeerListenAddr: sshMode === "direct" ? remoteListenAddr.trim() : "",
      installIfMissing,
    });
  };

  const onEnableWebPush = async () => {
    setPushStatusMsg(undefined);
    const key = vapidKey.data?.publicKeyBase64url;
    if (!key) {
      setPushStatusMsg(m.spec06_push_unavailable());
      return;
    }
    try {
      const sub = await subscribeBrowserToWebPush(key);
      await registerPush.mutateAsync({
        deviceId: deviceLabel.trim() || "browser-pwa",
        endpoint: sub.endpoint,
        p256dhBase64url: sub.p256dhBase64url,
        authBase64url: sub.authBase64url,
      });
      await pairedDevices.refetch();
      setPushStatusMsg(m.spec06_push_enabled_ok());
    } catch (error) {
      setPushStatusMsg(error instanceof Error ? error.message : String(error));
    }
  };

  const devices = pairedDevices.data?.devices ?? [];

  return (
    <div className="flex flex-col gap-6">
      <SettingsCard>
        <SettingsCardHeader title={m.spec06_ssh_title()} description={m.spec06_ssh_description()} />
        <div className="flex flex-col gap-3 p-4">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
            <Input
              value={sshDestination}
              onChange={(event) => setSshDestination(event.target.value)}
              placeholder="keiko@devbox.tailnet"
              aria-label={m.spec06_ssh_destination_label()}
            />
            <Input
              value={sshAlias}
              onChange={(event) => setSshAlias(event.target.value)}
              placeholder={m.spec06_ssh_alias_placeholder()}
              aria-label={m.spec06_ssh_alias_placeholder()}
            />
            <Input
              value={sshPort}
              onChange={(event) => setSshPort(event.target.value)}
              placeholder="22"
              inputMode="numeric"
              aria-label={m.spec06_ssh_port_label()}
            />
          </div>
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-3">
              <Select
                value={sshMode}
                onValueChange={(val) => setSshMode(val as "tunnel" | "direct")}
              >
                <SelectTrigger className="h-8 w-[220px]">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="tunnel">{m.spec06_ssh_mode_tunnel()}</SelectItem>
                  <SelectItem value="direct">{m.spec06_ssh_mode_direct()}</SelectItem>
                </SelectContent>
              </Select>
              {sshMode === "direct" ? (
                <Input
                  value={remoteListenAddr}
                  onChange={(event) => setRemoteListenAddr(event.target.value)}
                  placeholder="devbox.tailnet:7443"
                  className="h-8 w-[200px]"
                />
              ) : null}
              <label className="flex items-center gap-2 text-xs text-tx2">
                <Switch checked={installIfMissing} onCheckedChange={setInstallIfMissing} />
                <span>{m.spec06_ssh_install_missing()}</span>
              </label>
            </div>
            <Button
              type="button"
              size="sm"
              disabled={!sshDestination.trim() || bootstrapSsh.isPending}
              onClick={onBootstrapSubmit}
            >
              {bootstrapSsh.isPending ? m.spec06_ssh_connecting() : m.spec06_ssh_connect_btn()}
            </Button>
          </div>
          {bootstrapSsh.isError ? (
            <p className="text-xs text-err">{describeConnectError(bootstrapSsh.error)}</p>
          ) : null}
        </div>
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader
          title={m.spec06_mobile_title()}
          description={m.spec06_mobile_description()}
        />
        <div className="flex flex-col gap-4 p-4">
          <div className="flex flex-wrap items-center gap-2">
            <Input
              value={deviceLabel}
              onChange={(event) => setDeviceLabel(event.target.value)}
              placeholder={m.spec06_mobile_device_placeholder()}
              className="h-8 max-w-[240px]"
            />
            <Button
              type="button"
              size="sm"
              disabled={createInvite.isPending}
              onClick={() => {
                setCopiedInvite(false);
                createInvite.mutate({
                  deviceLabel: deviceLabel.trim() || "Mobile PWA",
                  ttlSeconds: 300,
                });
              }}
            >
              {m.spec06_mobile_generate_qr()}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={registerPush.isPending}
              onClick={() => void onEnableWebPush()}
            >
              {m.spec06_push_enable_btn()}
            </Button>
          </div>

          {pushStatusMsg ? <p className="text-xs text-tx2">{pushStatusMsg}</p> : null}
          {createInvite.isError ? (
            <p className="text-xs text-err">{describeConnectError(createInvite.error)}</p>
          ) : null}

          {inviteUrl ? (
            <div className="flex flex-wrap items-center gap-4 rounded border border-b1 bg-s2 p-3">
              <svg
                viewBox="0 0 21 21"
                className="size-24 shrink-0 rounded bg-white p-1.5"
                role="img"
                aria-label={m.spec06_pad_2()}
              >
                {qrMatrix.map((row, rowIndex) =>
                  row.map((filled, colIndex) =>
                    filled ? (
                      <rect
                        key={`${rowIndex}-${colIndex}`}
                        x={colIndex}
                        y={rowIndex}
                        width={1}
                        height={1}
                        fill="#0b0d12"
                      />
                    ) : null,
                  ),
                )}
              </svg>
              <div className="flex min-w-0 flex-1 flex-col gap-2">
                <span className="truncate font-mono text-xs text-foreground">{inviteUrl}</span>
                <div className="flex items-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    variant="secondary"
                    onClick={() => {
                      void navigator.clipboard?.writeText(inviteUrl);
                      setCopiedInvite(true);
                    }}
                  >
                    {copiedInvite ? m.spec06_invite_copied() : m.spec06_invite_copy()}
                  </Button>
                </div>
              </div>
            </div>
          ) : null}

          {devices.length > 0 ? (
            <div className="border-t border-b1 pt-2">
              <SettingsTableHead className="grid-cols-[1.4fr_110px_100px]">
                <span>{m.spec06_device_col()}</span>
                <span>{m.spec06_pad_3()}</span>
                <span />
              </SettingsTableHead>
              {devices.map((device) => (
                <SettingsTableRow key={device.deviceId} className="grid-cols-[1.4fr_110px_100px]">
                  <span className="truncate font-medium text-foreground">
                    {device.deviceLabel || device.deviceId}
                  </span>
                  <StatusPill tone={device.pushEnabled ? "ok" : "idle"}>
                    {device.pushEnabled ? m.common_active() : m.settings_peer_offline()}
                  </StatusPill>
                  <Button
                    type="button"
                    size="sm"
                    variant="secondary"
                    disabled={revokeDevice.isPending}
                    onClick={() => {
                      revokeDevice.mutate(
                        { deviceId: device.deviceId },
                        { onSuccess: () => void pairedDevices.refetch() },
                      );
                    }}
                  >
                    {m.spec06_device_revoke()}
                  </Button>
                </SettingsTableRow>
              ))}
            </div>
          ) : null}
        </div>
      </SettingsCard>
    </div>
  );
}

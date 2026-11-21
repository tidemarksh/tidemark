// What a machine gives its guest through the firmware's interfaces (`design/cloudimage-ja.md` 3.4), as QEMU's
// `-fw_cfg name=…,string=…` and `-smbios type=11,value=…` do: fw_cfg items (Ignition reads `opt/com.coreos/config`,
// systemd its credentials under `opt/io.systemd.credentials/`) and SMBIOS OEM strings (systemd reads
// `io.systemd.credential:<name>=<value>`). They are passed as written.

import { For } from "solid-js";
import type { FwCfgItem } from "@tidemarksh/runtime";

import { AddIcon, RemoveIcon } from "../icons.ts";

export function GuestDataFields(props: {
  fwCfg: FwCfgItem[];
  smbiosStrings: string[];
  onFwCfg: (items: FwCfgItem[]) => void;
  onSmbiosStrings: (strings: string[]) => void;
}) {
  const setItem = (index: number, change: Partial<FwCfgItem>) =>
    props.onFwCfg(props.fwCfg.map((item, k) => (k === index ? { ...item, ...change } : item)));
  const setString = (index: number, text: string) =>
    props.onSmbiosStrings(props.smbiosStrings.map((old, k) => (k === index ? text : old)));
  return (
    <>
      <fieldset class="field">
        <legend>fw_cfg items</legend>
        <span class="hint">
          Files the guest reads from the firmware configuration device, as QEMU's -fw_cfg gives them: Ignition reads
          opt/com.coreos/config, systemd reads its credentials under opt/io.systemd.credentials/.
        </span>
        <For each={props.fwCfg} keyed={false}>
          {(item, index) => (
            <div class="field">
              <div class="field-row">
                <input
                  value={item().name}
                  placeholder="opt/com.coreos/config"
                  spellcheck={false}
                  onInput={(event) => setItem(index, { name: event.currentTarget.value })}
                />
                <button type="button" onClick={() => props.onFwCfg(props.fwCfg.filter((_, k) => k !== index))}>
                  <RemoveIcon />
                  Remove
                </button>
              </div>
              <textarea
                rows={6}
                class="code"
                spellcheck={false}
                value={item().text}
                onInput={(event) => setItem(index, { text: event.currentTarget.value })}
              />
            </div>
          )}
        </For>
        <button type="button" onClick={() => props.onFwCfg([...props.fwCfg, { name: "", text: "" }])}>
          <AddIcon />
          Add fw_cfg item
        </button>
      </fieldset>
      <fieldset class="field">
        <legend>SMBIOS OEM strings</legend>
        <span class="hint">
          Strings of the SMBIOS type 11 table, as QEMU's -smbios type=11 gives them: systemd reads
          io.systemd.credential:name=value.
        </span>
        <For each={props.smbiosStrings} keyed={false}>
          {(text, index) => (
            <div class="field-row">
              <input
                value={text()}
                placeholder="io.systemd.credential:name=value"
                spellcheck={false}
                onInput={(event) => setString(index, event.currentTarget.value)}
              />
              <button
                type="button"
                onClick={() => props.onSmbiosStrings(props.smbiosStrings.filter((_, k) => k !== index))}
              >
                <RemoveIcon />
                Remove
              </button>
            </div>
          )}
        </For>
        <button type="button" onClick={() => props.onSmbiosStrings([...props.smbiosStrings, ""])}>
          <AddIcon />
          Add SMBIOS string
        </button>
      </fieldset>
    </>
  );
}

import { useRef, useState } from "react";
import { useMutation } from "@tanstack/react-query";

import { chooseZipGameExecutable, installZipGame, type ZipGameInstalled } from "./api";
import { CommandErrorNotice } from "./CommandErrorNotice";

/**
 * File → Install ZIP game…
 *
 * Rust owns the ZIP, the location, the consent and the installation it later
 * picks an EXE for. This hook only starts those native dialogs and shows what
 * they reported, so it holds no path that could be sent back.
 */
export function useZipGameInstall() {
  // Written before the call, so two menu clicks delivered before React
  // renders cannot start two native flows. Rust refuses an overlap as well.
  const busy = useRef(false);
  const [installed, setInstalled] = useState<ZipGameInstalled | null>(null);
  const install = useMutation({
    mutationFn: installZipGame,
    meta: { noInvalidationReason: "A ZIP game is a separate folder; no displayed query reads it." },
    // Null is a cancelled dialog. It must not hide an earlier installation
    // that may still be waiting for its EXE choice.
    onSuccess: (result) => {
      if (result) setInstalled(result);
    },
    onSettled: () => {
      busy.current = false;
    },
  });
  const choose = useMutation({
    mutationFn: chooseZipGameExecutable,
    meta: { noInvalidationReason: "An EXE choice is stored beside the ZIP game; no displayed query reads it." },
    onSuccess: (result) => setInstalled(result),
    onSettled: () => {
      busy.current = false;
    },
  });

  const startInstall = () => {
    if (busy.current) return;
    busy.current = true;
    choose.reset();
    install.mutate();
  };
  const startChoice = () => {
    if (busy.current) return;
    busy.current = true;
    install.reset();
    choose.mutate();
  };

  const pending = install.isPending || choose.isPending;
  const cancelled = install.isSuccess && install.data === null;
  const visible = pending || cancelled || install.error !== null || choose.error !== null || installed !== null;
  const notice = visible ? (
    <section className="card" aria-label="ZIP game installation">
      {installed ? (
        <div>
          <strong>ZIP game installed</strong>
          <p>Location: <code className="zip-game-path">{installed.installation}</code></p>
          <ExecutableStatus executable={installed.executable} />
        </div>
      ) : null}
      {install.isPending ? <p role="status">Installing a ZIP game. Follow the Windows dialogs.</p> : null}
      {choose.isPending ? <p role="status">Choose an EXE in the Windows dialog.</p> : null}
      {cancelled ? <p role="status">ZIP install cancelled. Nothing new was installed.</p> : null}
      {install.error ? (
        <CommandErrorNotice error={install.error} heading="GMM did not finish installing the ZIP game." />
      ) : null}
      {choose.error ? <CommandErrorNotice error={choose.error} heading="GMM did not select an EXE." /> : null}
      <div className="row">
        {install.error ? <button onClick={startInstall} disabled={pending}>Start again…</button> : null}
        {installed?.executable.status === "selectionNeeded" ? (
          <button onClick={startChoice} disabled={pending}>Choose EXE…</button>
        ) : null}
        {!pending ? (
          <button
            onClick={() => {
              install.reset();
              choose.reset();
              // An unanswered EXE choice has no other route in the window.
              if (installed?.executable.status !== "selectionNeeded") setInstalled(null);
            }}
          >
            Dismiss
          </button>
        ) : null}
      </div>
    </section>
  ) : null;

  return { startInstall, notice };
}

function ExecutableStatus({ executable }: { executable: ZipGameInstalled["executable"] }) {
  switch (executable.status) {
    case "selected":
      return (
        <p>
          Selected EXE: <code className="zip-game-path">{executable.program}</code>. GMM cannot start ZIP games yet.
        </p>
      );
    case "selectionNeeded":
      return (
        <p>
          EXE selection needed: this game has {executable.candidates} EXE files and none is selected.
          Choose one here before you close GMM or run setup again.
        </p>
      );
    case "noneFound":
      return <p>No EXE was found in this ZIP, so none is selected.</p>;
  }
}

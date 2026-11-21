// #/dev/sample (development server only): adds the sample data, then shows the machine list.

import { useNavigate } from "@solidjs/router";
import { onSettled, useContext } from "solid-js";

import { AppContext } from "../app.tsx";
import { addSampleData } from "./sample.ts";

export default function SamplePage() {
  const app = useContext(AppContext);
  const navigate = useNavigate();

  onSettled(() => {
    void app
      .runTask("Add sample data", (progress) => addSampleData(app.store, (line) => progress(undefined, line)))
      .catch(() => {})
      .finally(() => {
        app.reload();
        navigate("/", { replace: true });
      });
  });

  return (
    <section class="page">
      <div class="header-row">
        <h1>Adding sample data</h1>
      </div>
      <p class="muted">Networks, ISO images and machines for looking at the screens.</p>
    </section>
  );
}

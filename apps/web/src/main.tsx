import { render } from "@solidjs/web";

import { Desktop } from "./components/Desktop.tsx";
import { RuntimeProvider } from "./runtime/machine.tsx";
import "./styles.css";
import { WmProvider } from "./wm/store.tsx";

const root = document.getElementById("app")!;

render(
  () => (
    <RuntimeProvider>
      <WmProvider>
        <Desktop />
      </WmProvider>
    </RuntimeProvider>
  ),
  root,
);

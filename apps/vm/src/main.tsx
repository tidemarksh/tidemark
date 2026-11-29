import { render } from "@solidjs/web";
import { VmStore } from "@tidemarksh/machine";

import { AppProvider } from "./app.tsx";
import { Router } from "./router.tsx";
import { loadKinds } from "./wasm.ts";
import "./styles.css";

const root = document.getElementById("app")!;

// (the store, and the machine kinds this page runs)
Promise.all([VmStore.open(), loadKinds()]).then(
  ([store]) =>
    render(
      () => (
        <AppProvider store={store}>
          <Router>{(props) => <>{props.children}</>}</Router>
        </AppProvider>
      ),
      root,
    ),
  (error: unknown) => {
    root.textContent = `This page cannot start: ${String(error)}`;
  },
);

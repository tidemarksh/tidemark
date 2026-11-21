import { render } from "@solidjs/web";
import { VmStore } from "@tidemarksh/runtime";

import { AppProvider } from "./app.tsx";
import { Router } from "./router.tsx";
import "./styles.css";

const root = document.getElementById("app")!;

VmStore.open().then(
  (store) =>
    render(
      () => (
        <AppProvider store={store}>
          <Router>{(props) => <>{props.children}</>}</Router>
        </AppProvider>
      ),
      root,
    ),
  (error: unknown) => {
    root.textContent = `This browser's storage cannot be opened: ${String(error)}`;
  },
);

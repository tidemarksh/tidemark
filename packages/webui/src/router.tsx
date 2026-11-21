import { createRouter, hashHistory } from "@solidjs/router";
import { lazy } from "solid-js";

import { ManagerLayout } from "./layout/ManagerLayout.tsx";
import { MachinePage } from "./pages/MachinePage.tsx";
import { NetworkPage } from "./pages/NetworkPage.tsx";
import { NotFoundPage } from "./pages/NotFoundPage.tsx";
import { OverviewPage } from "./pages/OverviewPage.tsx";
import { StoragePage } from "./pages/StoragePage.tsx";
import { VmDetailPage } from "./pages/VmDetailPage.tsx";
import { VmListPage } from "./pages/VmListPage.tsx";

// Hash history: the app is static files on any web server, which may not rewrite paths to index.html.
// Links are plain `#/...` anchors (explicitLinks keeps the router from intercepting them); code navigates with
// useNavigate.
export const Router = createRouter({
  history: hashHistory(),
  explicitLinks: true,
  routes: [
    { path: "/machine/:id", component: MachinePage },
    {
      path: "/",
      component: ManagerLayout,
      children: [
        { path: "/", component: VmListPage },
        { path: "/vms/:id", component: VmDetailPage },
        { path: "/storage", component: StoragePage },
        { path: "/network", component: NetworkPage },
        { path: "/overview", component: OverviewPage },
        // Development server only: the production build drops this route and its module. MODE, not DEV: DEV follows
        // NODE_ENV, which a shell may have set to "production" even for the development server.
        ...(import.meta.env.MODE === "development"
          ? [{ path: "/dev/sample", component: lazy(() => import("./dev/SamplePage.tsx")) }]
          : []),
      ],
    },
    { path: "*404", component: NotFoundPage },
  ],
});

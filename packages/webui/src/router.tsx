import { createRouter, hashHistory } from "@solidjs/router";

import { ManagerLayout } from "./layout/ManagerLayout.tsx";
import { HostPage } from "./pages/HostPage.tsx";
import { MachinePage } from "./pages/MachinePage.tsx";
import { NetworkPage } from "./pages/NetworkPage.tsx";
import { NotFoundPage } from "./pages/NotFoundPage.tsx";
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
        { path: "/host", component: HostPage },
      ],
    },
    { path: "*404", component: NotFoundPage },
  ],
});

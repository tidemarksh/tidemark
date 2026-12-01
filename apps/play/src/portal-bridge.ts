// The bridge page: an iframe of this site in a portal's page, which hands the portal a connection to the machine's tab.
import { portalBridge } from "@tidemarksh/sdk";

import { portalSite } from "./portal-site.ts";

portalBridge(portalSite === undefined ? {} : { site: portalSite });

import { describe, expect, it } from "vite-plus/test";

import { newNetworkConfig, nextFreeSubnet, parseSubnet, subnetPlan, validateNetworkConfig } from "./network.ts";

describe("subnets", () => {
  it("parses CIDR text and refuses host bits", () => {
    expect(parseSubnet("10.0.1.0/24")).toEqual({ base: 0x0a000100, prefix: 24 });
    expect(parseSubnet("10.0.1.5/24")).toBeUndefined();
    expect(parseSubnet("10.0.256.0/24")).toBeUndefined();
    expect(parseSubnet("10.0.1.0")).toBeUndefined();
  });

  it("plans the gateway and the leases", () => {
    expect(subnetPlan(parseSubnet("192.168.10.0/24")!)).toEqual({
      gateway: "192.168.10.1",
      firstLease: "192.168.10.2",
      lastLease: "192.168.10.254",
      size: 256,
    });
  });

  it("picks the first free 10.0.N.0/24", () => {
    expect(nextFreeSubnet([])).toBe("10.0.1.0/24");
    expect(nextFreeSubnet(["10.0.1.0/24", "10.0.2.0/23"])).toBe("10.0.4.0/24");
  });
});

describe("validateNetworkConfig", () => {
  it("accepts a new network and checks names, prefixes, ranges and overlaps", () => {
    const config = newNetworkConfig("n1", "Lab", []);
    expect(validateNetworkConfig(config, [])).toEqual({ errors: [], warnings: [] });
    expect(validateNetworkConfig(config, [{ name: "lab", subnet: "10.9.0.0/16" }]).errors).toHaveLength(1);
    expect(validateNetworkConfig({ ...config, subnet: "10.0.0.0/31" }, []).errors).toHaveLength(1);
    expect(validateNetworkConfig({ ...config, subnet: "8.8.8.0/24" }, []).warnings).toHaveLength(1);
    expect(validateNetworkConfig(config, [{ name: "Wide", subnet: "10.0.0.0/16" }]).warnings).toHaveLength(1);
    // out to the internet needs the services (DHCP gives the gateway and DNS)
    expect(validateNetworkConfig({ ...config, internet: true }, []).errors).toHaveLength(0);
    expect(validateNetworkConfig({ ...config, internet: true, services: false }, []).errors).toHaveLength(1);
  });
});

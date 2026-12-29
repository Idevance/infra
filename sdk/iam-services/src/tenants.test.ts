import { describe, expect, it } from "vitest";
import { HttpCore } from "./http.js";
import { TenantsApi } from "./tenants.js";

interface RecordedCall {
  url: string;
  init: RequestInit;
}

function fakeFetch(responder: (call: RecordedCall) => { status: number; body: unknown }) {
  const calls: RecordedCall[] = [];
  const impl = (async (input: string | URL, init?: RequestInit) => {
    const call: RecordedCall = { url: String(input), init: init ?? {} };
    calls.push(call);
    const res = responder(call);
    return new Response(res.body === undefined || res.body === null ? "" : JSON.stringify(res.body), {
      status: res.status,
      headers: { "content-type": "application/json" },
    });
  }) as typeof fetch;
  return { impl, calls };
}

describe("TenantsApi", () => {
  it("page 默认无查询串且携带 Bearer", async () => {
    const { impl, calls } = fakeFetch(() => ({ status: 200, body: { items: [], total: 0, page: 1, size: 20 } }));
    const api = new TenantsApi(new HttpCore({ fetch: impl, getToken: () => "tok" }));
    const res = await api.page();
    expect(calls[0].url).toBe("http://127.0.0.1:3000/v1/iam/tenants");
    expect((calls[0].init.headers as Record<string, string>)["Authorization"]).toBe("Bearer tok");
    expect(res.total).toBe(0);
  });

  it("page 透传 keyword/status/分页", async () => {
    const { impl, calls } = fakeFetch(() => ({
      status: 200,
      body: {
        items: [{ id: 1, slug: "default", display_name: "Default Tenant", status: "active", created_at: "", updated_at: "" }],
        total: 1,
        page: 2,
        size: 10,
      },
    }));
    const api = new TenantsApi(new HttpCore({ fetch: impl, getToken: () => "tok" }));
    const res = await api.page({ keyword: "团队", status: "active", page: 2, size: 10 });
    expect(calls[0].url).toBe("http://127.0.0.1:3000/v1/iam/tenants?keyword=%E5%9B%A2%E9%98%9F&status=active&page=2&size=10");
    expect(res.items[0].slug).toBe("default");
  });
});
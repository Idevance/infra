// 租户 / 团队管理（iam-service，经网关 /v1/iam/tenants*）。仅平台管理员可读。

import type { HttpCore } from "./http.js";
import type { TenantListResponse, TenantQuery } from "./types.js";

export class TenantsApi {
  constructor(private readonly http: HttpCore) {}

  /** 分页查询租户列表：GET /v1/iam/tenants。 */
  page(query: TenantQuery = {}): Promise<TenantListResponse> {
    return this.http.get<TenantListResponse>("/v1/iam/tenants", { params: query, auth: true });
  }
}
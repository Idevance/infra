package io.idevance.model;

import com.fasterxml.jackson.annotation.JsonProperty;

/**
 * One announcement recipient scope, mirroring the server DTO
 * {@code ScopeInput}: {@code {"scope_type": "user"|"role"|"dept", "scope_id": "..."}}.
 */
public class ScopeInput {

    public enum ScopeType {
        @JsonProperty("user") USER,
        @JsonProperty("role") ROLE,
        @JsonProperty("dept") DEPT
    }

    private ScopeType scopeType;
    private String scopeId;

    public ScopeInput() {}

    public ScopeInput(ScopeType scopeType, String scopeId) {
        this.scopeType = scopeType;
        this.scopeId = scopeId;
    }

    @JsonProperty("scope_type")
    public ScopeType getScopeType() { return scopeType; }
    @JsonProperty("scope_type")
    public void setScopeType(ScopeType v) { this.scopeType = v; }

    @JsonProperty("scope_id")
    public String getScopeId() { return scopeId; }
    @JsonProperty("scope_id")
    public void setScopeId(String v) { this.scopeId = v; }
}

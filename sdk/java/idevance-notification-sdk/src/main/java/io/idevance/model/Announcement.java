package io.idevance.model;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;

import java.time.Instant;

/**
 * Announcement resource as returned by notification-service.
 *
 * <p>Aligned with the server DTO {@code services/notification-service/src/models.rs}
 * (`Announcement`): JSON fields are snake_case, list/detail items both carry
 * {@code expire_at} and the caller-specific {@code read} flag.
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public class Announcement {
    private Long id;
    private String title;
    private String body;
    private Instant publishAt;
    private Instant expireAt;
    private boolean pinned;
    private boolean popover;
    /** draft | scheduled | published | revoked */
    private String status;
    private String createdBy;
    private Instant createdAt;
    /** whether the current user has read this announcement (server fills per caller) */
    private boolean read;

    public Long getId() { return id; }
    public void setId(Long id) { this.id = id; }

    public String getTitle() { return title; }
    public void setTitle(String title) { this.title = title; }

    public String getBody() { return body; }
    public void setBody(String body) { this.body = body; }

    @JsonProperty("publish_at")
    public Instant getPublishAt() { return publishAt; }
    @JsonProperty("publish_at")
    public void setPublishAt(Instant v) { this.publishAt = v; }

    @JsonProperty("expire_at")
    public Instant getExpireAt() { return expireAt; }
    @JsonProperty("expire_at")
    public void setExpireAt(Instant v) { this.expireAt = v; }

    public boolean isPinned() { return pinned; }
    public void setPinned(boolean pinned) { this.pinned = pinned; }

    public boolean isPopover() { return popover; }
    public void setPopover(boolean popover) { this.popover = popover; }

    public String getStatus() { return status; }
    public void setStatus(String status) { this.status = status; }

    @JsonProperty("created_by")
    public String getCreatedBy() { return createdBy; }
    @JsonProperty("created_by")
    public void setCreatedBy(String v) { this.createdBy = v; }

    @JsonProperty("created_at")
    public Instant getCreatedAt() { return createdAt; }
    @JsonProperty("created_at")
    public void setCreatedAt(Instant v) { this.createdAt = v; }

    public boolean isRead() { return read; }
    public void setRead(boolean read) { this.read = read; }
}

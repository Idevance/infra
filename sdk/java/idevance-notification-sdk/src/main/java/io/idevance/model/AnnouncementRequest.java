package io.idevance.model;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;

import java.time.Instant;
import java.util.List;

/**
 * Request body for {@code POST /v1/notification/announcements}.
 *
 * <p>Aligned with the server DTO {@code CreateAnnouncement}
 * ({@code services/notification-service/src/models.rs}): snake_case JSON,
 * recipients are typed {@link ScopeInput} entries ({@code scope_type} =
 * user | role | dept plus {@code scope_id}).
 */
@JsonInclude(JsonInclude.Include.NON_NULL)
public class AnnouncementRequest {
    private String title;
    private String body;
    private Instant publishAt;
    private Instant expireAt;
    private boolean pinned;
    private boolean popover;
    private List<ScopeInput> recipients;

    public AnnouncementRequest() {}

    public static Builder builder() { return new Builder(); }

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

    public List<ScopeInput> getRecipients() { return recipients; }
    public void setRecipients(List<ScopeInput> recipients) { this.recipients = recipients; }

    public static final class Builder {
        private final AnnouncementRequest r = new AnnouncementRequest();

        public Builder title(String v) { r.title = v; return this; }
        public Builder body(String v) { r.body = v; return this; }
        public Builder publishAt(Instant v) { r.publishAt = v; return this; }
        public Builder expireAt(Instant v) { r.expireAt = v; return this; }
        public Builder pinned(boolean v) { r.pinned = v; return this; }
        public Builder popover(boolean v) { r.popover = v; return this; }
        public Builder recipients(List<ScopeInput> v) { r.recipients = v; return this; }

        public AnnouncementRequest build() { return r; }
    }
}

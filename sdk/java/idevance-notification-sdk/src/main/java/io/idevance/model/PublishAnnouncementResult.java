package io.idevance.model;

import com.fasterxml.jackson.annotation.JsonProperty;

/**
 * Response of {@code POST /v1/notification/announcements/{id}/publish}.
 *
 * <p>The server answers {@code {"id": n, "status": "published", "user_count": n}}
 * — <b>not</b> a full {@link Announcement}; {@code user_count} is the number of
 * users the announcement was delivered to.
 */
public class PublishAnnouncementResult {
    private long id;
    private String status;
    private long userCount;

    public long getId() { return id; }
    public void setId(long id) { this.id = id; }

    public String getStatus() { return status; }
    public void setStatus(String status) { this.status = status; }

    @JsonProperty("user_count")
    public long getUserCount() { return userCount; }
    @JsonProperty("user_count")
    public void setUserCount(long v) { this.userCount = v; }
}

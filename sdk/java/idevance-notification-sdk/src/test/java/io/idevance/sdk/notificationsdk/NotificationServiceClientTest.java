package io.idevance.notificationsdk;

import io.idevance.exception.NotificationAuthException;
import io.idevance.exception.NotificationException;
import io.idevance.exception.NotificationRateLimitException;
import io.idevance.model.Announcement;
import io.idevance.model.AnnouncementRequest;
import io.idevance.model.PageResult;
import io.idevance.model.PublishAnnouncementResult;
import io.idevance.model.ScopeInput;
import okhttp3.mockwebserver.MockResponse;
import okhttp3.mockwebserver.MockWebServer;
import okhttp3.mockwebserver.RecordedRequest;
import org.junit.jupiter.api.AfterEach;
import org.junit.jupiter.api.BeforeEach;
import org.junit.jupiter.api.Test;

import java.time.Instant;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicReference;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

class NotificationServiceClientTest {

    private MockWebServer server;
    private NotificationServiceClient client;
    private AtomicReference<String> bearer;

    @BeforeEach
    void setUp() throws Exception {
        server = new MockWebServer();
        server.start();
        bearer = new AtomicReference<>("test-token");
        client = new NotificationServiceClient(server.url("/").toString(), bearer::get);
    }

    @AfterEach
    void tearDown() throws Exception {
        server.shutdown();
    }

    /** 服务端真实响应体（services/notification-service/src/rest.rs + models.rs）。 */
    private static final String ANNOUNCEMENT_JSON = "{"
            + "\"id\":1,\"title\":\"Maintenance window\",\"body\":\"02:00 UTC\","
            + "\"publish_at\":\"2026-07-18T00:00:00Z\",\"expire_at\":null,"
            + "\"pinned\":true,\"popover\":false,\"status\":\"published\","
            + "\"created_by\":\"admin\",\"created_at\":\"2026-07-15T00:00:00Z\","
            + "\"read\":false}";

    @Test
    void createAnnouncement_returns_server_id_and_posts_server_shaped_body() throws Exception {
        // 服务端创建只返回 201 + {"id": n}，不是完整 Announcement。
        server.enqueue(new MockResponse()
                .setResponseCode(201)
                .setBody("{\"id\":42}")
                .addHeader("Content-Type", "application/json"));

        AnnouncementRequest req = AnnouncementRequest.builder()
                .title("pm-release")
                .body("PM 0.1.0 released")
                .publishAt(Instant.parse("2026-12-01T08:00:00Z"))
                .pinned(false)
                .popover(true)
                .recipients(Arrays.asList(
                        new ScopeInput(ScopeInput.ScopeType.USER, "u-1"),
                        new ScopeInput(ScopeInput.ScopeType.ROLE, "r-2")))
                .build();

        long id = client.createAnnouncement(req);
        assertEquals(42L, id);

        RecordedRequest http = server.takeRequest();
        assertEquals("POST", http.getMethod());
        assertEquals("/v1/notification/announcements", http.getPath());
        assertEquals("Bearer test-token", http.getHeader("Authorization"));
        String sent = http.getBody().readUtf8();
        // 请求体必须是对齐服务端 CreateAnnouncement 的 snake_case 形状。
        assertTrue(sent.contains("\"title\":\"pm-release\""), sent);
        assertTrue(sent.contains("\"body\":\"PM 0.1.0 released\""), sent);
        assertTrue(sent.contains("\"publish_at\":\"2026-12-01T08:00:00Z\""), sent);
        assertTrue(sent.contains("\"popover\":true"), sent);
        assertTrue(sent.contains("\"scope_type\":\"user\""), sent);
        assertTrue(sent.contains("\"scope_id\":\"u-1\""), sent);
        assertTrue(sent.contains("\"scope_type\":\"role\""), sent);
        assertTrue(sent.contains("\"scope_id\":\"r-2\""), sent);
    }

    @Test
    void createAnnouncement_rejects_success_response_without_id() {
        server.enqueue(new MockResponse().setResponseCode(201).setBody("{}"));
        AnnouncementRequest req = AnnouncementRequest.builder()
                .title("x")
                .body("y")
                .publishAt(Instant.parse("2026-12-01T08:00:00Z"))
                .recipients(Arrays.asList(new ScopeInput(ScopeInput.ScopeType.USER, "u-1")))
                .build();
        NotificationException error = assertThrows(NotificationException.class,
                () -> client.createAnnouncement(req));
        assertEquals(0, error.getStatusCode());
    }

    @Test
    void listMyAnnouncements_parses_server_shaped_announcements() throws Exception {
        server.enqueue(new MockResponse()
                .setResponseCode(200)
                .setBody("{\"items\":[" + ANNOUNCEMENT_JSON + "],\"total\":1,\"page\":1,\"size\":20}")
                .addHeader("Content-Type", "application/json"));

        PageResult<Announcement> page = client.listMyAnnouncements(true, 1, 20);
        assertEquals(1L, page.getTotal());
        Announcement a = page.getItems().get(0);
        assertEquals("Maintenance window", a.getTitle());
        assertEquals("02:00 UTC", a.getBody());
        assertEquals("published", a.getStatus());
        assertEquals("admin", a.getCreatedBy());
        assertEquals(Instant.parse("2026-07-18T00:00:00Z"), a.getPublishAt());
        assertNull(a.getExpireAt());
        assertTrue(a.isPinned());
        assertFalse(a.isRead());

        RecordedRequest http = server.takeRequest();
        assertEquals("/v1/notification/announcements?pinned=true&page=1&size=20", http.getPath());
    }

    @Test
    void publishAnnouncement_parses_id_status_user_count() throws Exception {
        // 服务端发布返回 {id,status,user_count}，不是完整 Announcement。
        server.enqueue(new MockResponse()
                .setResponseCode(200)
                .setBody("{\"id\":42,\"status\":\"published\",\"user_count\":3}")
                .addHeader("Content-Type", "application/json"));

        PublishAnnouncementResult result = client.publishAnnouncement(42L);
        assertEquals(42L, result.getId());
        assertEquals("published", result.getStatus());
        assertEquals(3L, result.getUserCount());

        RecordedRequest http = server.takeRequest();
        assertEquals("POST", http.getMethod());
        assertEquals("/v1/notification/announcements/42/publish", http.getPath());
    }

    @Test
    void publishAnnouncement_throws_AuthException_on_401() {
        server.enqueue(new MockResponse().setResponseCode(401).setBody("unauthorized"));
        assertThrows(NotificationAuthException.class, () -> client.publishAnnouncement(1L));
    }

    @Test
    void unreadCount_returns_long() throws Exception {
        server.enqueue(new MockResponse()
                .setResponseCode(200)
                .setBody("{\"count\":7}")
                .addHeader("Content-Type", "application/json"));
        long count = client.unreadCount();
        assertEquals(7L, count);
    }

    @Test
    void unreadCount_rejects_success_response_without_count() {
        server.enqueue(new MockResponse().setResponseCode(200).setBody("{}"));
        NotificationException error = assertThrows(NotificationException.class, () -> client.unreadCount());
        assertEquals(0, error.getStatusCode());
    }

    @Test
    void markAsRead_sends_post_id_read() throws Exception {
        server.enqueue(new MockResponse().setResponseCode(200).setBody("{\"ok\":true,\"changed\":true}"));
        client.markAsRead(99L);
        RecordedRequest http = server.takeRequest();
        assertEquals("POST", http.getMethod());
        assertEquals("/v1/notification/announcements/99/read", http.getPath());
    }

    @Test
    void createAnnouncement_rejects_missing_required_fields_before_http_call() {
        AnnouncementRequest missingRecipients = AnnouncementRequest.builder()
                .title("maintenance")
                .body("details")
                .publishAt(Instant.parse("2026-12-01T08:00:00Z"))
                .build();

        assertThrows(IllegalArgumentException.class,
                () -> client.createAnnouncement(missingRecipients));
        assertThrows(IllegalArgumentException.class,
                () -> client.createAnnouncement(null));
        assertEquals(0, server.getRequestCount());
    }

    @Test
    void createAnnouncement_throws_RateLimitException_on_429() {
        server.enqueue(new MockResponse().setResponseCode(429).setBody("rate limit"));
        AnnouncementRequest req = AnnouncementRequest.builder()
                .title("x")
                .body("y")
                .publishAt(Instant.parse("2026-12-01T08:00:00Z"))
                .recipients(Arrays.asList(new ScopeInput(ScopeInput.ScopeType.USER, "u-1")))
                .build();
        assertThrows(NotificationRateLimitException.class, () -> client.createAnnouncement(req));
    }

    @Test
    void createAnnouncement_throws_NotificationException_on_500() {
        server.enqueue(new MockResponse().setResponseCode(500).setBody("server err"));
        AnnouncementRequest req = AnnouncementRequest.builder()
                .title("x")
                .body("y")
                .publishAt(Instant.parse("2026-12-01T08:00:00Z"))
                .recipients(Arrays.asList(new ScopeInput(ScopeInput.ScopeType.USER, "u-1")))
                .build();
        assertThrows(NotificationException.class, () -> client.createAnnouncement(req));
    }
}

package io.idevance.httpclient;

import java.time.Duration;

public class IdevanceHttpOptions {
    public Duration connectTimeout = Duration.ofSeconds(5);
    public Duration readTimeout = Duration.ofSeconds(15);
    public int retryCount = 1;
    public String userAgent = "idevance-http-client/1.0.0";
}

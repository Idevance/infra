package io.idevance.Exceptions;

public class IdevanceHttpException extends RuntimeException {
    private final int statusCode;
    private final String details;

    public IdevanceHttpException(String message) {
        this(message, 0, null);
    }

    public IdevanceHttpException(String message, int statusCode, String details) {
        super(message);
        this.statusCode = statusCode;
        this.details = details;
    }

    public int getStatusCode() {
        return statusCode;
    }

    public String getDetails() {
        return details;
    }
}

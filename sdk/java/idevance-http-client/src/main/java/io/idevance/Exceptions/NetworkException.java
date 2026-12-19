package io.idevance.Exceptions;

public class NetworkException extends IdevanceHttpException {
    public NetworkException(String message) {
        super(message);
    }

    public NetworkException(String message, Throwable cause) {
        super(message);
        initCause(cause);
    }
}

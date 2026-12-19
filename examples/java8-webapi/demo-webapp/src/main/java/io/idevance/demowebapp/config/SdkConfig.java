package io.idevance.config;

import io.idevance.httpclient.IdevanceHttpClient;
import io.idevance.notificationsdk.NotificationServiceClient;
import io.idevance.token.TokenServerClientClient;
import io.idevance.token.TokenServerUserClient;
import io.idevance.user.UserServiceClientClient;
import io.idevance.user.UserServiceUserClient;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;

@Configuration
public class SdkConfig {

    @Bean
    public UserServiceUserClient userServiceUserClient(IdevanceCoderProperties properties) {
        return UserServiceUserClient.login(
                properties.getGateway().getBaseUrl(),
                properties.getIam().getUsername(),
                properties.getIam().getPassword());
    }

    @Bean
    public TokenServerUserClient tokenServerUserClient(IdevanceCoderProperties properties) {
        return TokenServerUserClient.login(
                properties.getGateway().getBaseUrl(),
                properties.getIam().getUsername(),
                properties.getIam().getPassword());
    }

    @Bean
    public UserServiceClientClient userServiceClientClient(IdevanceCoderProperties properties) {
        return UserServiceClientClient.create(
                properties.getGateway().getBaseUrl(),
                properties.getClient().getApiKey(),
                properties.getClient().getApiSecret(),
                properties.getClient().getCode());
    }

    @Bean
    public TokenServerClientClient tokenServerClientClient(IdevanceCoderProperties properties) {
        return TokenServerClientClient.create(
                properties.getGateway().getBaseUrl(),
                properties.getClient().getApiKey(),
                properties.getClient().getApiSecret(),
                properties.getClient().getCode());
    }

    @Bean
    public IdevanceHttpClient kudiHttpClient() {
        return IdevanceHttpClient.create();
    }

    @Bean
    public NotificationServiceClient notificationServiceClient(IdevanceCoderProperties properties) {
        // Supply a current bearer token here when the host application manages one.
        return new NotificationServiceClient(properties.getGateway().getBaseUrl(), () -> null);
    }
}
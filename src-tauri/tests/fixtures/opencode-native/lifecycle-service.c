// 仅供 macOS 受控起窗测试。单条回环连接必须依次核对 info、契约、一次 POST、原 SID 和 info 回读。
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/socket.h>

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--version")) {
        puts("2.6.6");
        return 0;
    }
    // 直接 exec 形态夹具。仅检查本次 PID 标记，既不连接服务也不写会话。
    if (argc == 3 && !strcmp(argv[1], "--session") && !strcmp(argv[2], "ses_history")) {
        alarm(12);
        char marker[64];
        snprintf(marker, sizeof(marker), "%032x:%d", 71, getpid());
        const char *actual = getenv("TUVIS_OC_DELIVERY");
        if (!actual || strcmp(marker,actual)) return 11;
        printf("%d\n", getpid());
        fflush(stdout);
        return getchar() == 'x' ? 0 : 12;
    }
    if (argc != 3 || strcmp(argv[1], "serve") || strcmp(argv[2], "--service")) return 1;
    alarm(30);
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    int reuse = 1;
    if (setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &reuse, sizeof(reuse))) return 10;
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    socklen_t len = sizeof(addr);
    if (bind(listener, (void *)&addr, len) || getsockname(listener, (void *)&addr, &len) || listen(listener, 1)) return 2;
    unsigned port = ntohs(addr.sin_port);
    printf("%u\n", port);
    fflush(stdout);
    int fd = accept(listener, NULL, NULL);
    if (!getenv("TUVIS_R3_BAD_CREATE")) close(listener);
    if (fd < 0) return 3;
    FILE *input = fdopen(fd, "r");
    char line[8192], info[512], session[8448] = {0};
    snprintf(info, sizeof(info), "{\"pid\":%d,\"version\":\"2.6.6\",\"urls\":[\"http://127.0.0.1:%u\"]}", getpid(), port);
    const char *requests[] = {"GET /api/info HTTP/1.1", "GET /openapi.json HTTP/1.1", "POST /api/session HTTP/1.1",
        "GET /api/session/ses_tuvis_0123456789abcdef0123456789abcdef HTTP/1.1", "GET /api/info HTTP/1.1"};
    // 负例在 POST 后关闭，由测试宿主在同端口接管，禁止再向其建连。
    int count = getenv("TUVIS_R3_DROP_AFTER_POST") ? 3 : 5;
    // 实际创建入口先独立核对登记，再在同一写连接上读 info 和契约。
    if (getenv("TUVIS_R3_BAD_CREATE")) {
        if (!fgets(line,sizeof(line),input) || strncmp(line,requests[0],strlen(requests[0]))) return 14;
        while (fgets(line,sizeof(line),input) && strcmp(line,"\r\n")) {}
        dprintf(fd,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: %zu\r\n\r\n%s",strlen(info),info);
        fclose(input);
        fd=accept(listener,NULL,NULL);
        close(listener);
        if (fd<0 || !(input=fdopen(fd,"r"))) return 15;
    }
    for (int i=0; i<count; ++i) {
        if (i==2 && getenv("TUVIS_R3_BAD_CREATE")) return fgetc(input)==EOF && feof(input) ? 0 : 13;
        if (!fgets(line,sizeof(line),input) || strncmp(line, requests[i],strlen(requests[i]))) return 4;
        int size = 0;
        while (fgets(line,sizeof(line),input) && strcmp(line,"\r\n")) {
            if (!strncasecmp(line,"content-length: ",16)) size=atoi(line+16);
        }
        if (size<0 || size>=sizeof(line) || fread(line,1,size,input)!=size) return 5;
        line[size]=0;
        if (i==2 && (!strstr(line,"ses_tuvis_") || !strstr(line,"tuvisCreateRequest"))) return 6;
        if (i==2) {
            if (line[0]!='{') return 16;
            snprintf(session,sizeof(session),"{\"data\":{\"projectID\":\"project_fixture\",%s}",line+1);
        }
        const char *body=(i==0 || i==4) ? info : session;
        if (i==1) {
            FILE *doc=fopen("session-lifecycle-2.6.6.json","rb");
            if (!doc || fseek(doc,0,SEEK_END)) return 7;
            long n=ftell(doc);
            rewind(doc);
            char *data=calloc(n+1,1);
            if (!data || fread(data,1,n,doc)!=n) return 8;
            fclose(doc);
            body=data;
        }
        dprintf(fd,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: %zu\r\n\r\n",strlen(body));
        for (size_t left=strlen(body);left;) {
            ssize_t n=write(fd,body,left);
            if (n<=0) return 9;
            left-=n;
            body+=n;
        }
    }
    fclose(input);
    return 0;
}

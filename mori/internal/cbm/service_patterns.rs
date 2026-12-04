//! Classify service call edges from qualified names and route literals.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int};
use std::ptr;

use crate::{ffi_output, graphql_document};

#[repr(i32)]
#[derive(Clone, Copy)]
enum Kind {
    None,
    Http,
    Async,
    Config,
    RouteReg,
    Grpc,
    Graphql,
    Trpc,
}

struct Library {
    id: &'static CStr,
    kind: Kind,
    broker: Option<&'static CStr>,
}

impl Library {
    const fn new(
        id: &'static CStr,
        kind: Kind,
        broker: Option<&'static CStr>,
    ) -> Self {
        Self { id, kind, broker }
    }
}

/* HTTP client libraries — match these substrings in the resolved QN.
 * Sources: github.com/easybase/awesome-http, official SDK docs, agent research */
static HTTP_LIBRARIES: &[Library] = &[
    /* Python */
    Library::new(c"requests", Kind::Http, None),
    Library::new(c"httpx", Kind::Http, None),
    Library::new(c"aiohttp", Kind::Http, None),
    Library::new(c"urllib", Kind::Http, None),
    Library::new(c"urllib3", Kind::Http, None),
    Library::new(c"httplib2", Kind::Http, None),
    Library::new(c"pycurl", Kind::Http, None),
    Library::new(c"treq", Kind::Http, None),
    Library::new(c"uplink", Kind::Http, None),
    /* JavaScript / TypeScript */
    Library::new(c"axios", Kind::Http, None),
    /* `import Axios from "axios"`: the capitalized default-import binding
     * (also axios's own Axios / AxiosInstance types). Matching is
     * case-sensitive, so without this entry `Axios.get(url)` fell through to
     * the `.get` route-suffix fallback and became a route registration. */
    Library::new(c"Axios", Kind::Http, None),
    /* Angular HttpClient (#2768). The receiver rows end in a dot, like "gin.":
     * a bare "this.http" / "$http" would also match this.httpAdapter.get
     * (NestJS route registration) and $httpBackend.expectGET (an AngularJS test
     * double), because an uppercase letter after an id counts as CamelCase
     * glue. A chain wrapped before the verb keeps its line break in the callee
     * text ("this.http\n      .post", prettier's style), so each receiver also
     * has a line-break twin: LF, and CR for CRLF files. Java/C# HttpClient is
     * already listed below. */
    Library::new(c"@angular/common/http", Kind::Http, None),
    Library::new(c"angular.common.http", Kind::Http, None),
    Library::new(c"this.http.", Kind::Http, None),
    Library::new(c"this.http\n", Kind::Http, None),
    Library::new(c"this.http\r", Kind::Http, None),
    Library::new(c"httpClient.", Kind::Http, None),
    Library::new(c"httpClient\n", Kind::Http, None),
    Library::new(c"httpClient\r", Kind::Http, None),
    Library::new(c"$http.", Kind::Http, None),
    Library::new(c"$http\n", Kind::Http, None),
    Library::new(c"$http\r", Kind::Http, None),
    Library::new(c"superagent", Kind::Http, None),
    Library::new(c"needle", Kind::Http, None),
    Library::new(c"node-fetch", Kind::Http, None),
    Library::new(c"undici", Kind::Http, None),
    Library::new(c"ofetch", Kind::Http, None),
    Library::new(c"wretch", Kind::Http, None),
    Library::new(c"sindresorhus/ky", Kind::Http, None),
    Library::new(c"phin", Kind::Http, None),
    /* Go */
    Library::new(c"net/http", Kind::Http, None),
    Library::new(c"resty", Kind::Http, None),
    Library::new(c"sling", Kind::Http, None),
    Library::new(c"heimdall", Kind::Http, None),
    Library::new(c"gentleman", Kind::Http, None),
    Library::new(c"retryablehttp", Kind::Http, None),
    /* Java / Kotlin */
    Library::new(c"HttpClient", Kind::Http, None),
    Library::new(c"OkHttp", Kind::Http, None),
    Library::new(c"okhttp3", Kind::Http, None),
    Library::new(c"RestTemplate", Kind::Http, None),
    Library::new(c"WebClient", Kind::Http, None),
    Library::new(c"Unirest", Kind::Http, None),
    Library::new(c"AsyncHttpClient", Kind::Http, None),
    Library::new(c"apache.http", Kind::Http, None),
    Library::new(c"Retrofit", Kind::Http, None),
    Library::new(c"Feign", Kind::Http, None),
    Library::new(c"ktor.client", Kind::Http, None),
    Library::new(c"kittinunf.fuel", Kind::Http, None),
    /* Rust */
    Library::new(c"reqwest", Kind::Http, None),
    Library::new(c"hyper", Kind::Http, None),
    Library::new(c"surf", Kind::Http, None),
    Library::new(c"ureq", Kind::Http, None),
    Library::new(c"isahc", Kind::Http, None),
    Library::new(c"attohttpc", Kind::Http, None),
    /* C# */
    Library::new(c"HttpClient", Kind::Http, None),
    Library::new(c"RestSharp", Kind::Http, None),
    Library::new(c"Flurl", Kind::Http, None),
    Library::new(c"Refit", Kind::Http, None),
    /* Ruby */
    Library::new(c"HTTParty", Kind::Http, None),
    Library::new(c"Faraday", Kind::Http, None),
    Library::new(c"RestClient", Kind::Http, None),
    Library::new(c"Typhoeus", Kind::Http, None),
    Library::new(c"Excon", Kind::Http, None),
    Library::new(c"Net::HTTP", Kind::Http, None),
    /* PHP */
    Library::new(c"Guzzle", Kind::Http, None),
    Library::new(c"guzzle", Kind::Http, None),
    Library::new(c"curl", Kind::Http, None),
    Library::new(c"Symfony\\HttpClient", Kind::Http, None),
    /* C/C++ */
    Library::new(c"cpr", Kind::Http, None),
    Library::new(c"cpp-httplib", Kind::Http, None),
    Library::new(c"Poco.Net", Kind::Http, None),
    Library::new(c"Beast", Kind::Http, None),
    /* Swift */
    Library::new(c"Alamofire", Kind::Http, None),
    Library::new(c"Moya", Kind::Http, None),
    Library::new(c"URLSession", Kind::Http, None),
    /* Dart */
    Library::new(c"Dio", Kind::Http, None),
    Library::new(c"dio", Kind::Http, None),
    Library::new(c"package:http", Kind::Http, None),
    Library::new(c"Chopper", Kind::Http, None),
    /* Elixir */
    Library::new(c"HTTPoison", Kind::Http, None),
    Library::new(c"Tesla", Kind::Http, None),
    Library::new(c"Finch", Kind::Http, None),
    Library::new(c"Mint.HTTP", Kind::Http, None),
    /* Scala */
    Library::new(c"sttp", Kind::Http, None),
    Library::new(c"akka.http", Kind::Http, None),
    Library::new(c"http4s", Kind::Http, None),
    Library::new(c"scalaj", Kind::Http, None),
    /* Haskell */
    Library::new(c"wreq", Kind::Http, None),
    Library::new(c"http-client", Kind::Http, None),
    Library::new(c"http-conduit", Kind::Http, None),
    Library::new(c"servant-client", Kind::Http, None),
    Library::new(c"Network.HTTP", Kind::Http, None),
    /* Lua */
    Library::new(c"socket.http", Kind::Http, None),
    Library::new(c"resty.http", Kind::Http, None),
    /* Glued-name libraries. match_qn needs an identifier boundary around an
     * id, so a library whose own name glues a lowercase prefix/suffix onto
     * another id ("grequests", "curlpp") is listed explicitly: no boundary
     * rule can tell "grequests" from "myrequests". */
    Library::new(c"grequests", Kind::Http, None), /* Python: gevent + requests */
    Library::new(c"txrequests", Kind::Http, None), /* Python: Twisted + requests */
    Library::new(c"redaxios", Kind::Http, None), /* JS: axios-compatible fetch client */
    Library::new(c"gaxios", Kind::Http, None), /* JS: Google's axios-style client */
    Library::new(c"libcurl", Kind::Http, None), /* C, node-libcurl */
    Library::new(c"curlpp", Kind::Http, None), /* C++ libcurl wrapper */
    Library::new(c"curlcpp", Kind::Http, None), /* C++ libcurl wrapper */
    Library::new(c"hyperlocal", Kind::Http, None), /* Rust: hyper over unix sockets */
    Library::new(c"guzzlehttp", Kind::Http, None), /* PHP: Guzzle's composer vendor */
];

/* Async dispatch / message broker libraries */
static ASYNC_LIBRARIES: &[Library] = &[
    /* GCP */
    Library::new(c"cloudtasks", Kind::Async, Some(c"cloud_tasks")),
    Library::new(c"cloud_tasks", Kind::Async, Some(c"cloud_tasks")),
    Library::new(c"cloud.tasks", Kind::Async, Some(c"cloud_tasks")),
    Library::new(c"CloudTasks", Kind::Async, Some(c"cloud_tasks")),
    Library::new(c"pubsub", Kind::Async, Some(c"pubsub")),
    Library::new(c"cloud.pubsub", Kind::Async, Some(c"pubsub")),
    Library::new(c"PubSub", Kind::Async, Some(c"pubsub")),
    /* AWS — use SDK module paths to avoid false positives.  cbm_fqn_compute
     * converts path slashes to '.', so a resolved local Go QN reads
     * "aws-sdk-go.service.sqs..."; include both slash and dot forms so the
     * substring match fires whether the id comes from an import path or a QN. */
    Library::new(c"aws-sdk-go/service/sqs", Kind::Async, Some(c"sqs")),
    Library::new(c"aws-sdk-go.service.sqs", Kind::Async, Some(c"sqs")),
    Library::new(c"aws_sdk_sqs", Kind::Async, Some(c"sqs")),
    Library::new(c"Amazon.SQS", Kind::Async, Some(c"sqs")),
    Library::new(c"@aws-sdk/client-sqs", Kind::Async, Some(c"sqs")),
    Library::new(c"boto3.client.sqs", Kind::Async, Some(c"sqs")),
    Library::new(c"aws-sdk-go/service/sns", Kind::Async, Some(c"sns")),
    Library::new(c"aws-sdk-go.service.sns", Kind::Async, Some(c"sns")),
    Library::new(c"aws_sdk_sns", Kind::Async, Some(c"sns")),
    Library::new(c"Amazon.SNS", Kind::Async, Some(c"sns")),
    Library::new(c"@aws-sdk/client-sns", Kind::Async, Some(c"sns")),
    Library::new(c"eventbridge", Kind::Async, Some(c"eventbridge")),
    Library::new(c"EventBridge", Kind::Async, Some(c"eventbridge")),
    Library::new(c"aws-sdk-go/service/lambda", Kind::Async, Some(c"lambda")),
    Library::new(c"aws-sdk-go.service.lambda", Kind::Async, Some(c"lambda")),
    Library::new(c"aws_sdk_lambda", Kind::Async, Some(c"lambda")),
    Library::new(c"@aws-sdk/client-lambda", Kind::Async, Some(c"lambda")),
    Library::new(c"stepfunctions", Kind::Async, Some(c"stepfunctions")),
    /* Azure */
    Library::new(c"ServiceBus", Kind::Async, Some(c"servicebus")),
    Library::new(c"Azure.Messaging", Kind::Async, Some(c"servicebus")),
    /* Kafka */
    Library::new(c"kafka", Kind::Async, Some(c"kafka")),
    Library::new(c"Kafka", Kind::Async, Some(c"kafka")),
    Library::new(c"kafkajs", Kind::Async, Some(c"kafka")),
    Library::new(c"sarama", Kind::Async, Some(c"kafka")),
    Library::new(c"rdkafka", Kind::Async, Some(c"kafka")),
    Library::new(c"confluent", Kind::Async, Some(c"kafka")),
    Library::new(c"Confluent.Kafka", Kind::Async, Some(c"kafka")),
    /* RabbitMQ */
    Library::new(c"amqp", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"AMQP", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"amqplib", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"RabbitMQ", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"lapin", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"MassTransit", Kind::Async, Some(c"rabbitmq")),
    /* NATS */
    Library::new(c"nats", Kind::Async, Some(c"nats")),
    Library::new(c"NATS", Kind::Async, Some(c"nats")),
    /* Redis pub/sub */
    Library::new(c"ioredis", Kind::Async, Some(c"redis")),
    /* Task queues */
    Library::new(c"celery", Kind::Async, Some(c"celery")),
    Library::new(c"Celery", Kind::Async, Some(c"celery")),
    Library::new(c"dramatiq", Kind::Async, Some(c"dramatiq")),
    Library::new(c"huey", Kind::Async, Some(c"huey")),
    Library::new(c"python-rq", Kind::Async, Some(c"rq")),
    Library::new(c"rq.Queue", Kind::Async, Some(c"rq")),
    Library::new(c"bullmq", Kind::Async, Some(c"bullmq")),
    Library::new(c"BullMQ", Kind::Async, Some(c"bullmq")),
    Library::new(c"bull.Queue", Kind::Async, Some(c"bull")),
    Library::new(c"Sidekiq", Kind::Async, Some(c"sidekiq")),
    Library::new(c"sidekiq", Kind::Async, Some(c"sidekiq")),
    Library::new(c"Resque", Kind::Async, Some(c"resque")),
    Library::new(c"GoodJob", Kind::Async, Some(c"goodjob")),
    Library::new(c"DelayedJob", Kind::Async, Some(c"delayed_job")),
    Library::new(c"Hangfire", Kind::Async, Some(c"hangfire")),
    Library::new(c"NServiceBus", Kind::Async, Some(c"nservicebus")),
    Library::new(c"asynq", Kind::Async, Some(c"asynq")),
    Library::new(c"RichardKnop/machinery", Kind::Async, Some(c"machinery")),
    /* Workflow engines — use specific module paths to avoid "Temporal" in Django etc. */
    Library::new(c"temporalio", Kind::Async, Some(c"temporal")),
    Library::new(c"@temporalio", Kind::Async, Some(c"temporal")),
    Library::new(c"temporal.client", Kind::Async, Some(c"temporal")),
    Library::new(c"temporal.worker", Kind::Async, Some(c"temporal")),
    Library::new(c"inngest", Kind::Async, Some(c"inngest")),
    /* Elixir */
    Library::new(c"Oban", Kind::Async, Some(c"oban")),
    Library::new(c"Broadway", Kind::Async, Some(c"broadway")),
    Library::new(c"GenStage", Kind::Async, Some(c"genstage")),
    Library::new(c"Phoenix.PubSub", Kind::Async, Some(c"phoenix_pubsub")),
    /* Scala */
    Library::new(c"Alpakka", Kind::Async, Some(c"alpakka")),
    /* MQTT */
    Library::new(c"mqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"paho.mqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"MQTTClient", Kind::Async, Some(c"mqtt")),
    Library::new(c"mosquitto", Kind::Async, Some(c"mqtt")),
    Library::new(c"asyncio_mqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"gmqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"rumqttc", Kind::Async, Some(c"mqtt")),
    /* NATS */
    Library::new(c"nats.go", Kind::Async, Some(c"nats")),
    Library::new(c"nats-py", Kind::Async, Some(c"nats")),
    Library::new(c"nats.ws", Kind::Async, Some(c"nats")),
    Library::new(c"nats.java", Kind::Async, Some(c"nats")),
    Library::new(c"nats.net", Kind::Async, Some(c"nats")),
    Library::new(c"async-nats", Kind::Async, Some(c"nats")),
    Library::new(c"nats.rs", Kind::Async, Some(c"nats")),
    /* Dapr pub/sub */
    Library::new(c"dapr.clients.grpc", Kind::Async, Some(c"dapr")),
    Library::new(c"DaprClient", Kind::Async, Some(c"dapr")),
    /* Glued-name libraries (see the note in http_libraries). */
    Library::new(c"aiokafka", Kind::Async, Some(c"kafka")),
    Library::new(c"pykafka", Kind::Async, Some(c"kafka")),
    Library::new(c"librdkafka", Kind::Async, Some(c"kafka")),
    Library::new(c"rdkafkacpp", Kind::Async, Some(c"kafka")),
    Library::new(c"rskafka", Kind::Async, Some(c"kafka")),
    Library::new(c"aioamqp", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"amqpstorm", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"pamqp", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"pyamqp", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"amqprs", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"amqpcpp", Kind::Async, Some(c"rabbitmq")),
    Library::new(c"pynats", Kind::Async, Some(c"nats")),
    Library::new(c"jnats", Kind::Async, Some(c"nats")),
    Library::new(c"aiomqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"amqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"hbmqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"umqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"mqttools", Kind::Async, Some(c"mqtt")),
    Library::new(c"emqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"rumqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"gomqtt", Kind::Async, Some(c"mqtt")),
    Library::new(c"libmosquitto", Kind::Async, Some(c"mqtt")),
    Library::new(c"mosquittopp", Kind::Async, Some(c"mqtt")),
    Library::new(c"pubsublite", Kind::Async, Some(c"pubsub")),
    Library::new(c"gocelery", Kind::Async, Some(c"celery")),
];

/* Config accessor libraries */
static CONFIG_LIBRARIES: &[Library] = &[
    /* Universal */
    Library::new(c"getenv", Kind::Config, None),
    Library::new(c"Getenv", Kind::Config, None),
    Library::new(c"getEnv", Kind::Config, None),
    Library::new(c"LookupEnv", Kind::Config, None),
    Library::new(c"lookupEnv", Kind::Config, None),
    Library::new(c"get_env", Kind::Config, None),
    Library::new(c"fetch_env", Kind::Config, None),
    Library::new(c"GetEnvironmentVariable", Kind::Config, None),
    Library::new(c"getProperty", Kind::Config, None),
    Library::new(c"getEnvironment", Kind::Config, None),
    /* Go */
    Library::new(c"viper", Kind::Config, None),
    Library::new(c"envconfig", Kind::Config, None),
    Library::new(c"godotenv", Kind::Config, None),
    /* Python */
    Library::new(c"decouple", Kind::Config, None),
    Library::new(c"dynaconf", Kind::Config, None),
    Library::new(c"dotenv", Kind::Config, None),
    /* JS/TS */
    Library::new(c"nconf", Kind::Config, None),
    Library::new(c"convict", Kind::Config, None),
    Library::new(c"envalid", Kind::Config, None),
    /* Rust */
    Library::new(c"dotenvy", Kind::Config, None),
    Library::new(c"figment", Kind::Config, None),
    Library::new(c"config-rs", Kind::Config, None),
    /* Java/Scala */
    Library::new(c"ConfigFactory", Kind::Config, None),
    Library::new(c"ConfigurationProperties", Kind::Config, None),
    /* Elixir */
    Library::new(c"Application.get_env", Kind::Config, None),
    Library::new(c"Application.fetch_env", Kind::Config, None),
    /* Glued-name accessors (see the note in http_libraries). */
    Library::new(c"wgetenv", Kind::Config, None), /* Windows CRT: _wgetenv, _wgetenv_s */
    Library::new(c"getenvb", Kind::Config, None), /* Python: os.getenvb */
    Library::new(c"qgetenv", Kind::Config, None), /* Qt */
    Library::new(c"dotenvx", Kind::Config, None), /* JS: @dotenvx/dotenvx */
    Library::new(c"phpdotenv", Kind::Config, None), /* PHP: vlucas/phpdotenv */
];

/* Route registration frameworks — callee resolves to one of these AND
 * has an HTTP method suffix → CBM_SVC_ROUTE_REG.
 * Distinguished from HTTP clients: "gin.GET" registers a handler,
 * "requests.get" makes an outbound HTTP call. */
static ROUTE_REG_LIBRARIES: &[Library] = &[
    /* Go */
    Library::new(c"gin-gonic/gin", Kind::RouteReg, None),
    Library::new(c"gin.", Kind::RouteReg, None),
    Library::new(c"go-chi/chi", Kind::RouteReg, None),
    Library::new(c"chi.", Kind::RouteReg, None),
    Library::new(c"gorilla/mux", Kind::RouteReg, None),
    Library::new(c"labstack/echo", Kind::RouteReg, None),
    Library::new(c"echo.", Kind::RouteReg, None),
    Library::new(c"gofiber/fiber", Kind::RouteReg, None),
    Library::new(c"fiber.", Kind::RouteReg, None),
    Library::new(c"net/http.ServeMux", Kind::RouteReg, None),
    Library::new(c"http.ServeMux", Kind::RouteReg, None),
    Library::new(c"httprouter", Kind::RouteReg, None),
    /* JavaScript / TypeScript */
    Library::new(c"express", Kind::RouteReg, None),
    Library::new(c"fastify", Kind::RouteReg, None),
    Library::new(c"koa-router", Kind::RouteReg, None),
    Library::new(c"hono", Kind::RouteReg, None),
    Library::new(c"hapi", Kind::RouteReg, None),
    /* Python (non-decorator, e.g., Flask add_url_rule) */
    Library::new(c"flask", Kind::RouteReg, None),
    Library::new(c"FastAPI", Kind::RouteReg, None),
    Library::new(c"starlette", Kind::RouteReg, None),
    /* PHP */
    Library::new(c"Laravel", Kind::RouteReg, None),
    Library::new(c"Illuminate.Routing", Kind::RouteReg, None),
    Library::new(c"Symfony.Routing", Kind::RouteReg, None),
    /* Kotlin */
    Library::new(c"ktor.server", Kind::RouteReg, None),
    Library::new(c"ktor.routing", Kind::RouteReg, None),
    /* Rust */
    Library::new(c"actix-web", Kind::RouteReg, None),
    Library::new(c"actix_web", Kind::RouteReg, None),
    Library::new(c"axum", Kind::RouteReg, None),
    Library::new(c"rocket", Kind::RouteReg, None),
    /* Java */
    Library::new(c"Spring", Kind::RouteReg, None),
    Library::new(c"jakarta.ws.rs", Kind::RouteReg, None),
    /* C# */
    Library::new(c"Microsoft.AspNetCore", Kind::RouteReg, None),
    Library::new(c"MapGet", Kind::RouteReg, None),
    Library::new(c"MapPost", Kind::RouteReg, None),
    /* Ruby */
    Library::new(c"ActionDispatch", Kind::RouteReg, None),
    Library::new(c"Sinatra", Kind::RouteReg, None),
    /* Elixir */
    Library::new(c"Phoenix.Router", Kind::RouteReg, None),
    /* Scala */
    Library::new(c"akka.http.scaladsl.server", Kind::RouteReg, None),
    Library::new(c"play.api.routing", Kind::RouteReg, None),
    /* Glued-name frameworks (see the note in http_libraries). */
    Library::new(c"apiflask", Kind::RouteReg, None), /* Python: Flask-based */
    Library::new(c"honox", Kind::RouteReg, None), /* JS: Hono meta-framework */
    Library::new(c"fasthttprouter", Kind::RouteReg, None), /* Go: httprouter for fasthttp */
];

/* gRPC client libraries — protobuf stub invocations */
static GRPC_LIBRARIES: &[Library] = &[
    /* Go */
    Library::new(c"google.golang.org/grpc", Kind::Grpc, None),
    Library::new(c"grpc.Dial", Kind::Grpc, None),
    Library::new(c"grpc.NewClient", Kind::Grpc, None),
    Library::new(c"grpc.DialContext", Kind::Grpc, None),
    /* Python */
    Library::new(c"grpc.insecure_channel", Kind::Grpc, None),
    Library::new(c"grpc.secure_channel", Kind::Grpc, None),
    Library::new(c"grpcio", Kind::Grpc, None),
    Library::new(c"grpc.aio", Kind::Grpc, None),
    /* Java/Kotlin */
    Library::new(c"io.grpc", Kind::Grpc, None),
    Library::new(c"ManagedChannelBuilder", Kind::Grpc, None),
    Library::new(c"ManagedChannel", Kind::Grpc, None),
    Library::new(c"newBlockingStub", Kind::Grpc, None),
    Library::new(c"newFutureStub", Kind::Grpc, None),
    /* C# */
    Library::new(c"Grpc.Net.Client", Kind::Grpc, None),
    Library::new(c"GrpcChannel", Kind::Grpc, None),
    Library::new(c"Grpc.Core", Kind::Grpc, None),
    /* JS/TS */
    Library::new(c"@grpc/grpc-js", Kind::Grpc, None),
    Library::new(c"grpc-web", Kind::Grpc, None),
    /* Rust */
    Library::new(c"tonic", Kind::Grpc, None),
    /* Dart/Flutter */
    Library::new(c"package:grpc", Kind::Grpc, None),
];

/* GraphQL client libraries */
static GRAPHQL_LIBRARIES: &[Library] = &[
    /* JS/TS */
    Library::new(c"graphql-request", Kind::Graphql, None),
    Library::new(c"@apollo/client", Kind::Graphql, None),
    Library::new(c"apollo-client", Kind::Graphql, None),
    Library::new(c"urql", Kind::Graphql, None),
    Library::new(c"graphql-tag", Kind::Graphql, None),
    /* Python */
    Library::new(c"gql", Kind::Graphql, None),
    Library::new(c"sgqlc", Kind::Graphql, None),
    Library::new(c"graphene", Kind::Graphql, None),
    /* Java */
    Library::new(c"graphql-java", Kind::Graphql, None),
    Library::new(c"DgsQueryExecutor", Kind::Graphql, None),
    /* Go */
    Library::new(c"graphql-go", Kind::Graphql, None),
    Library::new(c"gqlgen", Kind::Graphql, None),
    /* Ruby */
    Library::new(c"graphql-ruby", Kind::Graphql, None),
    /* Rust */
    Library::new(c"async-graphql", Kind::Graphql, None),
    Library::new(c"juniper", Kind::Graphql, None),
    /* Glued-name libraries (see the note in http_libraries). */
    Library::new(c"gqlparser", Kind::Graphql, None), /* Go: vektah/gqlparser */
    Library::new(c"gqlgenc", Kind::Graphql, None), /* Go: gqlgen client generator */
    Library::new(c"aiogqlc", Kind::Graphql, None), /* Python: asyncio GraphQL client */
];

/* tRPC libraries (TypeScript only) */
static TRPC_LIBRARIES: &[Library] = &[
    Library::new(c"@trpc/server", Kind::Trpc, None),
    Library::new(c"@trpc/client", Kind::Trpc, None),
    Library::new(c"@trpc/react-query", Kind::Trpc, None),
    Library::new(c"createTRPCRouter", Kind::Trpc, None),
    Library::new(c"createTRPCProxyClient", Kind::Trpc, None),
];

/* Route registration method suffixes — matched on callee name.
 * These are methods on router objects that register handlers. */
static ROUTE_REG_SUFFIXES: &[(&[u8], Option<&CStr>)] = &[
    /* HTTP method registrations */
    (b".GET", Some(c"GET")),
    (b".Get", Some(c"GET")),
    (b".get", Some(c"GET")),
    (b".POST", Some(c"POST")),
    (b".Post", Some(c"POST")),
    (b".post", Some(c"POST")),
    (b".PUT", Some(c"PUT")),
    (b".Put", Some(c"PUT")),
    (b".put", Some(c"PUT")),
    (b".DELETE", Some(c"DELETE")),
    (b".Delete", Some(c"DELETE")),
    (b".delete", Some(c"DELETE")),
    (b".PATCH", Some(c"PATCH")),
    (b".Patch", Some(c"PATCH")),
    (b".patch", Some(c"PATCH")),
    /* Handle/HandleFunc (Go stdlib, gorilla) */
    (b".Handle", Some(c"ANY")),
    (b".HandleFunc", Some(c"ANY")),
    (b".handle", Some(c"ANY")),
    /* Framework-specific route registration */
    (b".Route", Some(c"ANY")),
    (b".route", Some(c"ANY")),
    (b"::get", Some(c"GET")),
    (b"::post", Some(c"POST")),
    (b"::put", Some(c"PUT")),
    (b"::delete", Some(c"DELETE")),
    (b"::patch", Some(c"PATCH")),
    /* Minimal API (C# ASP.NET) */
    (b".MapGet", Some(c"GET")),
    (b".MapPost", Some(c"POST")),
    (b".MapPut", Some(c"PUT")),
    (b".MapDelete", Some(c"DELETE")),
    /* Router mounting / prefix registration (any method) */
    (b".include_router", Some(c"ANY")),
    (b".mount", Some(c"ANY")),
    (b".add_url_rule", Some(c"ANY")),
    (b".register_blueprint", Some(c"ANY")),
    (b".use", Some(c"ANY")),
    (b".register", Some(c"ANY")),
    (b".add_route", Some(c"ANY")),
    (b".add_api_route", Some(c"ANY")),
    (b".add_api_websocket_route", Some(c"ANY")),
    /* FastAPI/Starlette WebSocket decorators (`@router.websocket('/ws')`,
     * `@app.websocket_route('/events')`): not an HTTP verb, so ANY — mirrors
     * .add_api_websocket_route above (#1245). */
    (b".websocket", Some(c"ANY")),
    (b".websocket_route", Some(c"ANY")),
];

/* ── HTTP method inference from function/method name suffix ───── */

static METHOD_SUFFIXES: &[(&[u8], Option<&CStr>)] = &[
    (b".get", Some(c"GET")),
    (b".Get", Some(c"GET")),
    (b".GET", Some(c"GET")),
    (b".post", Some(c"POST")),
    (b".Post", Some(c"POST")),
    (b".POST", Some(c"POST")),
    (b".put", Some(c"PUT")),
    (b".Put", Some(c"PUT")),
    (b".PUT", Some(c"PUT")),
    (b".delete", Some(c"DELETE")),
    (b".Delete", Some(c"DELETE")),
    (b".DELETE", Some(c"DELETE")),
    (b".patch", Some(c"PATCH")),
    (b".Patch", Some(c"PATCH")),
    (b".PATCH", Some(c"PATCH")),
    (b".head", Some(c"HEAD")),
    (b".Head", Some(c"HEAD")),
    (b".HEAD", Some(c"HEAD")),
    (b".options", Some(c"OPTIONS")),
    (b".Options", Some(c"OPTIONS")),
    (b"GetAsync", Some(c"GET")),
    (b"PostAsync", Some(c"POST")),
    (b"PutAsync", Some(c"PUT")),
    (b"DeleteAsync", Some(c"DELETE")),
    (b"SendAsync", None),
    (b"getForObject", Some(c"GET")),
    (b"getForEntity", Some(c"GET")),
    (b"postForObject", Some(c"POST")),
    (b"postForEntity", Some(c"POST")),
];

static LIBRARIES: &[&[Library]] = &[
    ROUTE_REG_LIBRARIES,
    HTTP_LIBRARIES,
    ASYNC_LIBRARIES,
    CONFIG_LIBRARIES,
    GRPC_LIBRARIES,
    GRAPHQL_LIBRARIES,
    TRPC_LIBRARIES,
];

type MatchCache = HashMap<Vec<u8>, Kind>;

thread_local! {
    static CACHE: RefCell<Option<MatchCache>> = const { RefCell::new(None) };
}

unsafe extern "C" {
    fn cbm_qn_callable_base_len_named(
        qn: *const c_char,
        name: *const c_char,
    ) -> usize;
}

unsafe fn read<'a>(text: *const c_char) -> Option<&'a CStr> {
    if text.is_null() {
        return None;
    }
    // SAFETY: C lends a live NUL-terminated string for the call.
    Some(unsafe { CStr::from_ptr(text) })
}

unsafe fn copy_string(out: *mut c_char, capacity: usize, text: &[u8]) {
    if out.is_null() || capacity == 0 {
        return;
    }
    let len = text.len().min(capacity - 1);
    // SAFETY: C supplies capacity writable bytes disjoint from text.
    unsafe {
        ptr::copy_nonoverlapping(text.as_ptr(), out.cast(), len);
        out.add(len).write(0);
        ffi_output::written(out, len + 1);
    }
}

fn heap_string(text: &[u8]) -> *mut c_char {
    // SAFETY: C callers free the result with the same C allocator.
    let out = unsafe { libc::malloc(text.len() + 1) }.cast();
    // SAFETY: malloc provided enough bytes, or returned NULL.
    unsafe { copy_string(out, text.len() + 1, text) };
    out
}

fn match_library(
    qn: &CStr,
    patterns: &'static [Library],
) -> Option<&'static Library> {
    let bytes = qn.to_bytes();
    if bytes.is_empty() {
        return None;
    }
    ffi_output::bytes(qn.to_bytes_with_nul());
    patterns.iter().find(|pattern| {
        let id = pattern.id.to_bytes();
        if id.is_empty() {
            return false;
        }
        let first = id[0];
        let last = id[id.len() - 1];
        let mut from = 0;
        while from < bytes.len() {
            // SAFETY: Both strings are NUL-terminated, and from is within qn.
            let hit = unsafe {
                libc::strstr(qn.as_ptr().add(from), pattern.id.as_ptr())
            };
            if hit.is_null() {
                break;
            }
            // SAFETY: strstr returned a pointer into qn.
            let start = unsafe { hit.offset_from(qn.as_ptr()) } as usize;
            let before = start == 0
                || !bytes[start - 1].is_ascii_alphanumeric()
                || !(first.is_ascii_lowercase() || first.is_ascii_digit());
            let after = !last.is_ascii_alphanumeric()
                || !bytes
                    .get(start + id.len())
                    .is_some_and(u8::is_ascii_lowercase);
            if before && after {
                return true;
            }
            from = start + 1;
        }
        false
    })
}

fn classify(qn: &CStr) -> Kind {
    if qn.is_empty() {
        return Kind::None;
    }
    let scan = || {
        LIBRARIES
            .iter()
            .find_map(|table| match_library(qn, table))
            .map_or(Kind::None, |entry| entry.kind)
    };

    CACHE.with_borrow_mut(|slot| {
        let Some(cache) = slot else {
            return scan();
        };
        let bytes = qn.to_bytes();
        if let Some(&kind) = cache.get(bytes) {
            return kind;
        }
        let kind = scan();
        let mut key = Vec::new();
        if cache.try_reserve(1).is_ok()
            && key.try_reserve_exact(bytes.len()).is_ok()
        {
            key.extend_from_slice(bytes);
            cache.insert(key, kind);
        }
        kind
    })
}

#[unsafe(no_mangle)]
extern "C" fn cbm_service_patterns_init() {}

#[unsafe(no_mangle)]
extern "C" fn cbm_service_pattern_cache_begin() {
    CACHE.with_borrow_mut(|slot| {
        if slot.is_none() {
            let mut cache = HashMap::new();
            if cache.try_reserve(8192).is_ok() {
                *slot = Some(cache);
            }
        }
    });
}

#[unsafe(no_mangle)]
extern "C" fn cbm_service_pattern_cache_end() {
    CACHE.with_borrow_mut(|slot| *slot = None);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_match(qn: *const c_char) -> Kind {
    // SAFETY: C supplies a live string or NULL.
    unsafe { read(qn) }.map_or(Kind::None, classify)
}

fn classify_named(qn: &CStr, name: Option<&CStr>) -> Kind {
    let Some(name) = name else {
        return classify(qn);
    };
    // SAFETY: Both strings remain live for the native qualified-name helper.
    let len =
        unsafe { cbm_qn_callable_base_len_named(qn.as_ptr(), name.as_ptr()) };
    let bytes = qn.to_bytes();
    if len == bytes.len() {
        return classify(qn);
    }
    let mut base = Vec::new();
    if base.try_reserve_exact(len + 1).is_err() {
        return Kind::None;
    }
    base.extend_from_slice(&bytes[..len]);
    base.push(0);
    // SAFETY: The prefix comes from a valid C string, with a new trailing NUL.
    classify(unsafe { CStr::from_bytes_with_nul_unchecked(&base) })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_match_named(
    qn: *const c_char,
    name: *const c_char,
) -> Kind {
    // SAFETY: C supplies live strings or NULL.
    let (qn, name) = unsafe { (read(qn), read(name)) };
    qn.map_or(Kind::None, |qn| classify_named(qn, name))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_match_in_project(
    qn: *const c_char,
    name: *const c_char,
    project: *const c_char,
) -> Kind {
    // SAFETY: C supplies live strings or NULL.
    let (qn, name, project) = unsafe { (read(qn), read(name), read(project)) };
    let Some(qn) = qn else {
        return Kind::None;
    };
    let mut qn = qn;
    if let Some(project) = project.filter(|project| !project.is_empty())
        && let Some(rest) =
            qn.to_bytes_with_nul().strip_prefix(project.to_bytes())
        && let Some(rest) = rest.strip_prefix(b".")
    {
        // SAFETY: A suffix of a NUL-terminated string includes its terminator.
        qn = unsafe { CStr::from_bytes_with_nul_unchecked(rest) };
    }
    classify_named(qn, name)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_broker(
    qn: *const c_char,
) -> *const c_char {
    // SAFETY: C supplies a live string or NULL.
    unsafe { read(qn) }
        .and_then(|qn| match_library(qn, ASYNC_LIBRARIES))
        .and_then(|entry| entry.broker)
        .map_or(ptr::null(), ffi_output::c_str)
}

fn suffix_method(
    callee: Option<&CStr>,
    suffixes: &[(&[u8], Option<&CStr>)],
) -> *const c_char {
    let Some(callee) = callee else {
        return ptr::null();
    };
    suffixes
        .iter()
        .find(|(suffix, _)| callee.to_bytes().ends_with(suffix))
        .and_then(|&(_, method)| method)
        .map_or(ptr::null(), ffi_output::c_str)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_route_method(
    callee: *const c_char,
) -> *const c_char {
    // SAFETY: C supplies a live callee or NULL.
    suffix_method(unsafe { read(callee) }, ROUTE_REG_SUFFIXES)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_http_method(
    callee: *const c_char,
) -> *const c_char {
    // SAFETY: C supplies a live callee or NULL.
    suffix_method(unsafe { read(callee) }, METHOD_SUFFIXES)
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_is_global_fetch(
    callee: *const c_char,
) -> bool {
    // SAFETY: C supplies a live callee or NULL.
    (unsafe { read(callee) }) == Some(c"fetch")
}

fn contains(bytes: &[u8], pattern: &[u8]) -> bool {
    bytes.windows(pattern.len()).any(|part| part == pattern)
}

fn ends_with_ascii_case(bytes: &[u8], suffix: &[u8]) -> bool {
    bytes.len() >= suffix.len()
        && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

fn client_navigation(callee: &[u8]) -> bool {
    let dot = callee.iter().rposition(|&byte| byte == b'.');
    let (receiver, method) =
        dot.map_or((&[][..], callee), |at| (&callee[..at], &callee[at + 1..]));
    matches!(
        method,
        b"navigate"
            | b"navigateByUrl"
            | b"navigateTo"
            | b"navigateForward"
            | b"navigateBack"
            | b"navigateRoot"
            | b"pushState"
            | b"replaceState"
    ) || (dot.is_none()
        && matches!(method, b"goto" | b"redirect" | b"permanentRedirect"))
        || (matches!(method, b"push" | b"replace" | b"prefetch")
            && (ends_with_ascii_case(receiver, b"router")
                || ends_with_ascii_case(receiver, b"history")))
        || (matches!(method, b"go" | b"assign" | b"replace")
            && ends_with_ascii_case(receiver, b"location"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_is_client_navigation(
    js_family: bool,
    callee: *const c_char,
) -> bool {
    // SAFETY: C supplies a live callee or NULL.
    js_family
        && unsafe { read(callee) }
            .is_some_and(|callee| client_navigation(callee.to_bytes()))
}

fn comment_text(text: &[u8]) -> bool {
    text.starts_with(b"/")
        && (text.iter().any(|byte| b"\n\r".contains(byte))
            || (text.len() >= 4
                && text.starts_with(b"/*")
                && text.ends_with(b"*/"))
            || text.starts_with(b"// ")
            || text.starts_with(b"//\t"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_is_comment_text(
    text: *const c_char,
) -> bool {
    // SAFETY: C supplies a live string or NULL.
    unsafe { read(text) }.is_some_and(|text| comment_text(text.to_bytes()))
}

fn delimiters(mut literal: &[u8]) -> Option<&[u8]> {
    let is_space = |byte: &u8| b" \t\n\r".contains(byte);
    let start = literal.iter().position(|byte| !is_space(byte))?;
    let end = literal.iter().rposition(|byte| !is_space(byte))?;
    literal = &literal[start..=end];
    if let [quote @ (b'"' | b'\'' | b'\x60'), inner @ .., close] = literal
        && quote == close
    {
        literal = inner;
    }
    (!literal.is_empty() && literal.len() < 1024).then_some(literal)
}

fn delimiter_or_filesystem_builder(callee: &[u8]) -> bool {
    let mut method = callee;
    if let Some(dot) = callee.iter().rposition(|&byte| byte == b'.')
        && dot + 1 < callee.len()
    {
        method = &callee[dot + 1..];
    }
    if let Some(colon) = callee.windows(2).position(|part| part == b"::")
        && colon + 2 < callee.len()
    {
        method = &callee[colon + 2..];
    }
    matches!(
        method,
        b"split"
            | b"rsplit"
            | b"partition"
            | b"join"
            | b"replace"
            | b"replaceAll"
            | b"match"
            | b"matchAll"
            | b"search"
            | b"test"
            | b"exec"
    ) || contains(callee, b"os.path.join")
        || contains(callee, b"path.join")
}

fn filesystem_path(path: &[u8]) -> bool {
    let mut segments = path[1..].split(|&byte| byte == b'/');
    let root = segments.next().unwrap_or_default();
    let hard_roots: &[&[u8]] = &[
        b"etc", b"root", b"var", b"usr", b"home", b"tmp", b"private", b"opt",
        b"bin", b"sbin", b"dev", b"proc", b"sys", b"run", b"lib", b"lib64",
        b"mnt", b"media", b"boot", b"srv", b"Users", b"Volumes",
    ];
    let hidden: &[&[u8]] = &[
        b".aws", b".azure", b".config", b".docker", b".env", b".git", b".gnupg",
        b".kube", b".ssh",
    ];
    if hard_roots.contains(&root)
        || hidden.contains(&root)
        || segments.any(|segment| hidden.contains(&segment))
    {
        return true;
    }

    let before_query = path
        .split(|byte| b"?#".contains(byte))
        .next()
        .unwrap_or_default();
    let leaf = before_query
        .rsplit(|&byte| byte == b'/')
        .next()
        .unwrap_or_default();
    let Some(dot) = leaf.iter().rposition(|&byte| byte == b'.') else {
        return false;
    };
    let extension = &leaf[dot..];
    let hard_exts: &[&[u8]] = &[
        b".cfg",
        b".conf",
        b".credentials",
        b".crt",
        b".db",
        b".env",
        b".ini",
        b".key",
        b".log",
        b".md",
        b".pdf",
        b".pem",
        b".pid",
        b".properties",
        b".rst",
        b".service",
        b".sock",
        b".socket",
        b".sqlite",
        b".toml",
        b".txt",
    ];
    let route =
        matches!(root, b"api" | b"apis" | b"graphql" | b"health" | b"metrics")
            || matches!(root, [b'v', b'0'..=b'9']);
    hard_exts.contains(&extension)
        || (!route
            && matches!(extension, b".json" | b".yaml" | b".yml" | b".xml"))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_is_http_route_literal(
    literal: *const c_char,
    callee: *const c_char,
) -> bool {
    // SAFETY: C supplies live strings or NULL.
    let (literal, callee) = unsafe { (read(literal), read(callee)) };
    let Some(path) = literal.and_then(|literal| delimiters(literal.to_bytes()))
    else {
        return false;
    };
    path.starts_with(b"http://")
        || path.starts_with(b"https://")
        || (path.starts_with(b"/")
            && !contains(path, b"://")
            && !comment_text(path)
            && !callee.is_some_and(|callee| {
                delimiter_or_filesystem_builder(callee.to_bytes())
            })
            && !filesystem_path(path))
}

fn mux_split(pattern: &[u8]) -> Option<(&[u8], usize)> {
    if pattern.starts_with(b"/") {
        return None;
    }
    let mut method_len = pattern
        .iter()
        .take_while(|byte| byte.is_ascii_uppercase())
        .count();
    let mut from = 0;
    if method_len > 0
        && pattern
            .get(method_len)
            .is_some_and(|byte| b" \t".contains(byte))
    {
        from = method_len
            + pattern[method_len..]
                .iter()
                .take_while(|byte| b" \t".contains(byte))
                .count();
    } else {
        method_len = 0;
    }
    let offset = from
        + pattern[from..]
            .iter()
            .position(|byte| b"/ \t\n\r".contains(byte))?;
    (pattern[offset] == b'/' && (method_len != 0 || offset != from))
        .then(|| (&pattern[..method_len], offset))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_mux_split(
    pattern: *const c_char,
    method: *mut c_char,
    capacity: usize,
) -> *const c_char {
    // SAFETY: C supplies a writable optional output and a live pattern or NULL.
    unsafe { copy_string(method, capacity, &[]) };
    let Some((verb, offset)) = unsafe { read(pattern) }
        .and_then(|pattern| mux_split(pattern.to_bytes()))
    else {
        return ptr::null();
    };
    if !verb.is_empty() && !method.is_null() {
        if verb.len() >= capacity {
            return ptr::null();
        }
        // SAFETY: Capacity has room for the verb and terminator.
        unsafe { copy_string(method, capacity, verb) };
    }
    // SAFETY: offset indexes the path within pattern.
    unsafe { pattern.add(offset) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_mux_route_path(
    callee: *const c_char,
    pattern: *const c_char,
) -> *const c_char {
    // SAFETY: C supplies live strings or NULL.
    let (callee, text) = unsafe { (read(callee), read(pattern)) };
    match (callee, text) {
        (Some(callee), Some(text))
            if !contains(text.to_bytes(), b"://")
                && (callee.to_bytes().ends_with(b".Handle")
                    || callee.to_bytes().ends_with(b".HandleFunc")) =>
        {
            mux_split(text.to_bytes()).map_or(ptr::null(), |(_, offset)| {
                // SAFETY: offset indexes the path within pattern.
                unsafe { pattern.add(offset) }
            })
        }
        _ => ptr::null(),
    }
}

fn operation_type(name: &[u8]) -> Option<&'static CStr> {
    match name {
        b"query" => Some(c"query"),
        b"mutation" => Some(c"mutation"),
        b"subscription" => Some(c"subscription"),
        _ => None,
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_operation(
    doc: *const c_char,
    kind_out: *mut *const c_char,
    name_out: *mut c_char,
    capacity: usize,
) -> bool {
    // SAFETY: C supplies live document bytes or NULL, and writable outputs.
    let identity = unsafe { read(doc) }
        .and_then(|doc| graphql_document::operation_identity(doc.to_bytes()));
    let (kind, name) = identity
        .map_or((c"operation", &[][..]), |(kind, name)| {
            (operation_type(kind).unwrap_or(c"operation"), name)
        });
    unsafe {
        ffi_output::write(kind_out, ffi_output::c_str(kind));
        copy_string(name_out, capacity, name);
    }
    !name_out.is_null() && capacity > 0 && !name.is_empty()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_js_interpolation_end(
    start: *const c_char,
    length: usize,
) -> *const c_char {
    if start.is_null() {
        return ptr::null();
    }
    // SAFETY: C lends this initialized range starting at the interpolation opener.
    let text = unsafe { std::slice::from_raw_parts(start.cast(), length) };
    let offset = graphql_document::interpolation_len(text);
    // SAFETY: The parser advances at most to the end of the borrowed range.
    unsafe { start.add(offset) }
}

fn signature(
    source: &CStr,
    require_keyword: bool,
    capacity: usize,
    shorthand: &mut bool,
) -> Option<Vec<u8>> {
    #[cfg(all(feature = "native-graphql-fixtures", not(test)))]
    crate::graphql_ffi::mark_document_fixture();
    graphql_document::signature(
        source.to_bytes(),
        require_keyword,
        capacity,
        shorthand,
    )
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_signature(
    doc: *const c_char,
    require_keyword: bool,
    out: *mut c_char,
    capacity: usize,
) -> bool {
    // SAFETY: C supplies an optional live document and writable output.
    let Some(doc) = (unsafe { read(doc) }) else {
        return false;
    };
    if out.is_null() || capacity == 0 {
        return false;
    }
    let output = signature(doc, require_keyword, capacity, &mut false);
    // SAFETY: out has capacity writable bytes.
    unsafe { copy_string(out, capacity, output.as_deref().unwrap_or_default()) };
    output.is_some()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_signature_alloc(
    doc: *const c_char,
    require_keyword: bool,
    shorthand_out: *mut bool,
) -> *mut c_char {
    let mut shorthand = false;
    // SAFETY: C supplies a live document or NULL and an optional flag.
    let output = unsafe { read(doc) }.and_then(|doc| {
        signature(doc, require_keyword, usize::MAX, &mut shorthand)
    });
    if !shorthand_out.is_null() {
        // SAFETY: C supplies optional writable storage.
        unsafe { ffi_output::write(shorthand_out, shorthand) };
    }
    output.as_deref().map_or(ptr::null_mut(), heap_string)
}

fn sig_parts(record: &[u8]) -> Option<(&'static CStr, &[u8], usize)> {
    let bar = record.iter().position(|&byte| byte == b'|')?;
    let next =
        bar + 1 + record[bar + 1..].iter().position(|&byte| byte == b'|')?;
    Some((
        operation_type(&record[..bar])?,
        &record[bar + 1..next],
        next + 1,
    ))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_sig_parts(
    sig: *const c_char,
    kind_out: *mut *const c_char,
    name_out: *mut c_char,
    capacity: usize,
) -> *const c_char {
    // SAFETY: C supplies a live signature or NULL and writable outputs.
    let parts = (!sig.is_null())
        .then(|| unsafe {
            let newline = libc::strchr(sig, c_int::from(b'\n'));
            let length = if newline.is_null() {
                libc::strlen(sig)
            } else {
                newline.offset_from(sig) as usize
            };
            sig_parts(std::slice::from_raw_parts(sig.cast(), length))
        })
        .flatten();
    let (kind, name, offset) = parts
        .map_or((ptr::null(), &[][..], None), |(kind, name, offset)| {
            (ffi_output::c_str(kind), name, Some(offset))
        });
    unsafe {
        ffi_output::write(kind_out, kind);
        copy_string(name_out, capacity, name);
    }
    offset.map_or(ptr::null(), |offset| {
        // SAFETY: offset indexes the paths inside sig, or its terminator.
        unsafe { sig.add(offset) }
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_sig_next(
    sig: *const c_char,
) -> *const c_char {
    if sig.is_null() {
        return ptr::null();
    }
    // SAFETY: C supplies a live signature. A newline precedes its terminator.
    unsafe {
        let newline = libc::strchr(sig, c_int::from(b'\n'));
        if newline.is_null() {
            ptr::null()
        } else {
            newline.add(1)
        }
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_sig_has_paths(
    sig: *const c_char,
) -> bool {
    // SAFETY: C supplies a live signature or NULL.
    unsafe { read(sig) }.is_some_and(|sig| {
        sig.to_bytes().split(|&byte| byte == b'\n').any(|record| {
            sig_parts(record).is_some_and(|(_, _, offset)| offset < record.len())
        })
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn cbm_service_pattern_graphql_sig_select(
    sig: *const c_char,
    operation: *const c_char,
) -> *mut c_char {
    // SAFETY: C supplies live strings or NULL.
    let (sig, name) = unsafe { (read(sig), read(operation)) };
    let (Some(sig), Some(name)) = (sig, name.filter(|name| !name.is_empty()))
    else {
        return ptr::null_mut();
    };
    let bytes = sig.to_bytes();
    let mut offset = 0;
    for record in bytes.split_inclusive(|&byte| byte == b'\n') {
        let line = record.strip_suffix(b"\n").unwrap_or(record);
        if let Some(bar) = line.iter().position(|&byte| byte == b'|')
            && bytes[offset + bar + 1..]
                .strip_prefix(name.to_bytes())
                .is_some_and(|tail| tail.starts_with(b"|"))
        {
            return heap_string(line);
        }
        offset += record.len();
    }
    ptr::null_mut()
}

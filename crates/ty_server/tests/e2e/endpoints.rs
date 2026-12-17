//! `by/endpoints`: the HTTP routes a project serves, for an editor's endpoints view

use anyhow::Result;
use lsp_types::{LspRequestMethod, MessageDirection, Request};
use ruff_db::system::SystemPath;
use serde_json::{Value, json};

use crate::TestServerBuilder;

enum Endpoints {}

impl Request for Endpoints {
    type Params = Value;
    type Result = Value;
    const METHOD: LspRequestMethod<'static> = LspRequestMethod::Custom("by/endpoints");
    const MESSAGE_DIRECTION: MessageDirection = MessageDirection::ClientToServer;
}

#[test]
fn a_route_is_listed_with_its_whole_path_handler_and_application() -> Result<()> {
    let main = SystemPath::new("project/app/main.by");
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .with_file(
            SystemPath::new("project/fastapi/__init__.py"),
            "from .applications import FastAPI as FastAPI\nfrom .routing import APIRouter as APIRouter\n",
        )?
        .with_file(
            SystemPath::new("project/fastapi/routing.py"),
            "from typing import Any, Callable\n\nclass APIRouter:\n    def __init__(self, *, prefix: str = '') -> None: ...\n    def get(self, path: str) -> Callable[[Callable[..., Any]], Callable[..., Any]]: ...\n",
        )?
        .with_file(
            SystemPath::new("project/fastapi/applications.py"),
            "from fastapi.routing import APIRouter\n\nclass FastAPI:\n    def include_router(self, router: APIRouter, *, prefix: str = '') -> None: ...\n",
        )?
        .with_file(SystemPath::new("project/app/__init__.by"), "")?
        .with_file(
            main,
            "from fastapi import APIRouter, FastAPI\n\nrouter = APIRouter(prefix='/items')\n\n@router.get('/{item_id}')\ndef read_item(item_id: int) -> int:\n    return item_id\n\napp = FastAPI()\napp.include_router(router, prefix='/v1')\n",
        )?
        .build()
        .wait_until_workspaces_are_initialized();

    let response = server.send_request_await::<Endpoints>(json!({}));
    let uri = server.file_uri(main);
    assert_eq!(
        response,
        json!([{
            "framework": "fastapi",
            "methods": ["GET"],
            "path": "/v1/items/{item_id}",
            "handler": {
                "name": "app.main.read_item",
                "uri": uri,
                "range": {"start": {"line": 4, "character": 0}, "end": {"line": 6, "character": 18}},
                "selectionRange": {"start": {"line": 5, "character": 4}, "end": {"line": 5, "character": 13}},
            },
            "declaration": {
                "uri": uri,
                "range": {"start": {"line": 4, "character": 1}, "end": {"line": 4, "character": 25}},
            },
            "application": {
                "name": "app.main.app",
                "uri": uri,
                "range": {"start": {"line": 8, "character": 0}, "end": {"line": 8, "character": 15}},
                "selectionRange": {"start": {"line": 8, "character": 0}, "end": {"line": 8, "character": 3}},
            },
        }])
    );
    Ok(())
}

/// django's `View`, its method decorators, and rest framework's views and routers, as far as
/// the methods of a route are read off them
const DJANGO: [(&str, &str); 13] = [
    (
        "project/django/urls/__init__.py",
        "from .conf import include as include, path as path\n",
    ),
    (
        "project/django/urls/conf.py",
        "from typing import Any\n\ndef include(arg: Any) -> Any: ...\ndef path(route: str, view: Any) -> Any: ...\n",
    ),
    (
        "project/django/views/__init__.py",
        "from .generic.base import View as View\n",
    ),
    (
        "project/django/views/generic/base.py",
        "\
from typing import Any, Callable

class View:
    http_method_names = ['get', 'post', 'put', 'patch', 'delete', 'head', 'options', 'trace']

    @classmethod
    def as_view(cls, **initkwargs: Any) -> Callable[..., Any]: ...
    def dispatch(self, request: Any) -> Any: ...
    def options(self, request: Any) -> Any: ...
",
    ),
    (
        "project/django/views/decorators/http.pyi",
        "\
from collections.abc import Callable, Container
from typing import Any, TypeVar

_F = TypeVar('_F', bound=Callable[..., Any])

def require_http_methods(request_method_list: Container[str]) -> Callable[[_F], _F]: ...

require_POST: Callable[[_F], _F]
require_safe: Callable[[_F], _F]
",
    ),
    ("project/rest_framework/__init__.py", ""),
    (
        "project/rest_framework/views.py",
        "\
from typing import Any, Callable

from django.views import View

class APIView(View):
    @classmethod
    def as_view(cls, **initkwargs: Any) -> Callable[..., Any]: ...
",
    ),
    (
        "project/rest_framework/decorators.py",
        "\
from typing import Any, Callable

def api_view(http_method_names: list[str] | None = None) -> Callable[[Any], Any]: ...
def action(
    methods: list[str] | None = None, detail: bool | None = None, url_path: str | None = None
) -> Callable[[Any], Any]: ...
",
    ),
    (
        "project/rest_framework/mixins.py",
        "\
from typing import Any

class ListModelMixin:
    def list(self, request: Any) -> Any: ...

class RetrieveModelMixin:
    def retrieve(self, request: Any) -> Any: ...
",
    ),
    (
        "project/rest_framework/viewsets.py",
        "\
from typing import Any, Callable

from rest_framework import mixins
from rest_framework.views import APIView

class ViewSetMixin:
    @classmethod
    def as_view(cls, actions: Any = None, **initkwargs: Any) -> Callable[..., Any]: ...

class ReadOnlyModelViewSet(
    mixins.RetrieveModelMixin, mixins.ListModelMixin, ViewSetMixin, APIView
): ...
",
    ),
    (
        "project/rest_framework/routers.py",
        r"
from collections import namedtuple
from typing import Any

Route = namedtuple('Route', ['url', 'mapping', 'name', 'detail', 'initkwargs'])
DynamicRoute = namedtuple('DynamicRoute', ['url', 'name', 'detail', 'initkwargs'])

class BaseRouter:
    def register(self, prefix: str, viewset: Any, basename: str | None = None) -> None: ...
    @property
    def urls(self) -> list[Any]: ...

class SimpleRouter(BaseRouter):
    routes = [
        Route(
            url=r'^{prefix}{trailing_slash}$',
            mapping={'get': 'list', 'post': 'create'},
            name='{basename}-list',
            detail=False,
            initkwargs={'suffix': 'List'},
        ),
        Route(
            url=r'^{prefix}/{lookup}{trailing_slash}$',
            mapping={'get': 'retrieve', 'delete': 'destroy'},
            name='{basename}-detail',
            detail=True,
            initkwargs={'suffix': 'Instance'},
        ),
        DynamicRoute(
            url=r'^{prefix}/{lookup}/{url_path}{trailing_slash}$',
            name='{basename}-{url_name}',
            detail=True,
            initkwargs={},
        ),
    ]

    def __init__(self, trailing_slash: bool = True, use_regex_path: bool = True) -> None: ...
",
    ),
    (
        "project/manage.py",
        "import os\n\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'settings')\n",
    ),
    ("project/settings.py", "ROOT_URLCONF = 'urls'\n"),
];

/// the methods and path of each route the project's `urls.py` serves
fn django_routes(views: &str, urls: &str) -> Result<Vec<(String, String)>> {
    let mut server = TestServerBuilder::new()?
        .with_workspace(SystemPath::new("project"), None)?
        .with_files(DJANGO)?
        .with_file(SystemPath::new("project/views.py"), views)?
        .with_file(SystemPath::new("project/urls.py"), urls)?
        .build()
        .wait_until_workspaces_are_initialized();

    let response = server.send_request_await::<Endpoints>(json!({}));
    let mut routes: Vec<(String, String)> = response
        .as_array()
        .into_iter()
        .flatten()
        .map(|endpoint| {
            let methods = endpoint["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("|");
            (methods, endpoint["path"].as_str().unwrap_or("").to_string())
        })
        .collect();
    routes.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(routes)
}

fn route(methods: &str, path: &str) -> (String, String) {
    (methods.to_string(), path.to_string())
}

#[test]
fn a_function_view_lists_the_methods_its_decorators_let_through() -> Result<()> {
    let routes = django_routes(
        "\
from django.views.decorators.http import require_POST, require_http_methods, require_safe

def anything(request: object) -> None: ...

@require_POST
def subscribe(request: object) -> None: ...

@require_safe
def safe(request: object) -> None: ...

@require_http_methods(['GET', 'PUT'])
@require_http_methods(['PUT'])
def stacked(request: object) -> None: ...
",
        "\
from django.urls import path

import views

urlpatterns = [
    path('anything/', views.anything),
    path('subscribe/', views.subscribe),
    path('safe/', views.safe),
    path('stacked/', views.stacked),
]
",
    )?;
    assert_eq!(
        routes,
        [
            route("", "/anything/"),
            route("GET|HEAD", "/safe/"),
            route("PUT", "/stacked/"),
            route("POST", "/subscribe/"),
        ]
    );
    Ok(())
}

#[test]
fn a_view_class_lists_the_methods_it_has_a_handler_for() -> Result<()> {
    let routes = django_routes(
        "\
from typing import Any

from django.views import View

class Read(View):
    def get(self, request: Any) -> Any: ...

class Narrowed(View):
    http_method_names = ['post']

    def get(self, request: Any) -> Any: ...
    def post(self, request: Any) -> Any: ...

class OwnDispatch(View):
    def dispatch(self, request: Any) -> Any: ...
    def get(self, request: Any) -> Any: ...
",
        "\
from django.urls import path

import views

urlpatterns = [
    path('read/', views.Read.as_view()),
    path('narrowed/', views.Narrowed.as_view()),
    path('given/', views.Narrowed.as_view(http_method_names=['get', 'options'])),
    path('own-dispatch/', views.OwnDispatch.as_view()),
]
",
    )?;
    assert_eq!(
        routes,
        [
            route("GET|OPTIONS", "/given/"),
            route("POST", "/narrowed/"),
            route("", "/own-dispatch/"),
            route("GET|HEAD|OPTIONS", "/read/"),
        ]
    );
    Ok(())
}

#[test]
fn a_rest_framework_view_lists_the_methods_rest_framework_dispatches() -> Result<()> {
    let routes = django_routes(
        "\
from typing import Any

from rest_framework.decorators import api_view
from rest_framework.views import APIView

@api_view(['POST'])
def create(request: Any) -> Any: ...

class Thing(APIView):
    def put(self, request: Any) -> Any: ...
",
        "\
from django.urls import path

import views

urlpatterns = [
    path('create/', views.create),
    path('thing/', views.Thing.as_view()),
]
",
    )?;
    assert_eq!(
        routes,
        [
            route("POST|OPTIONS", "/create/"),
            route("PUT|OPTIONS", "/thing/"),
        ]
    );
    Ok(())
}

#[test]
fn a_router_lists_the_routes_it_builds_for_each_registration() -> Result<()> {
    let routes = django_routes(
        "\
from typing import Any

from rest_framework import viewsets
from rest_framework.decorators import action

class Items(viewsets.ReadOnlyModelViewSet):
    @action(detail=True, methods=['post'], url_path='mark-read')
    def mark_read(self, request: Any, pk: Any = None) -> Any: ...
",
        "\
from django.urls import include, path
from rest_framework.routers import SimpleRouter

import views

router = SimpleRouter(trailing_slash=False)
router.register('items', views.Items, basename='item')

urlpatterns = [path('api/', include(router.urls))]
",
    )?;
    assert_eq!(
        routes,
        [
            route("GET|HEAD|OPTIONS", "/api/items"),
            route("GET|HEAD|OPTIONS", "/api/items/(?P<pk>[^/.]+)"),
            route("POST|OPTIONS", "/api/items/(?P<pk>[^/.]+)/mark-read"),
        ]
    );
    Ok(())
}

#[test]
fn a_router_lists_the_routes_a_registration_it_cannot_read_leaves_served() -> Result<()> {
    let routes = django_routes(
        "\
from typing import Any

from rest_framework import viewsets

class Items(viewsets.ReadOnlyModelViewSet): ...

class OwnAsView(viewsets.ReadOnlyModelViewSet):
    @classmethod
    def as_view(cls, actions: Any = None, **initkwargs: Any) -> Any: ...
",
        "\
from django.urls import include, path
from rest_framework.routers import SimpleRouter

import views

router = SimpleRouter(trailing_slash=False, use_regex_path=False)
router.register('items', views.Items, basename='item')
router.register('own', views.OwnAsView, basename='own')
router.register('others', views.Items, basename='other')
router.register('own/more', views.Items, basename='more')

urlpatterns = [path('api/', include(router.urls))]
",
    )?;
    assert_eq!(
        routes,
        [
            route("GET|HEAD|OPTIONS", "/api/items"),
            route("GET|HEAD|OPTIONS", "/api/items/<str:pk>"),
            route("GET|HEAD|OPTIONS", "/api/others"),
            route("GET|HEAD|OPTIONS", "/api/others/<str:pk>"),
        ]
    );
    Ok(())
}

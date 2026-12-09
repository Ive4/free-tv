#include <napi/native_api.h>

#include <cstdint>
#include <memory>
#include <string>

extern "C" char *hghub_remote_execute(const uint8_t *input, size_t len);
extern "C" void hghub_remote_free(char *reply);
napi_value Transcribe(napi_env env, napi_callback_info info);
napi_value OpenSpeechModel(napi_env env, napi_callback_info info);
napi_value OpenSpeechStream(napi_env env, napi_callback_info info);

namespace {
constexpr size_t MaxRequestBytes = 96 * 1024;
// JSON can escape each byte of a 2 MiB proxy file as a six-byte sequence.
constexpr size_t MaxProxyImportBytes = MaxRequestBytes + 6 * 2 * 1024 * 1024;

struct Command {
    napi_async_work work{};
    napi_deferred receiver{};
    std::string request;
    std::unique_ptr<char, decltype(&hghub_remote_free)> reply{nullptr, hghub_remote_free};
};

void Work(napi_env, void *data) {
    auto &command = *static_cast<Command *>(data);
    command.reply.reset(hghub_remote_execute(
        reinterpret_cast<const uint8_t *>(command.request.data()), command.request.size()));
}

void Complete(napi_env env, napi_status status, void *data) {
    std::unique_ptr<Command> command(static_cast<Command *>(data));
    napi_value result;
    if (status == napi_ok) {
        napi_create_string_utf8(env, command->reply.get(), NAPI_AUTO_LENGTH, &result);
        napi_resolve_deferred(env, command->receiver, result);
    } else {
        napi_create_string_utf8(env, "鸿蒙遥控请求已取消。", NAPI_AUTO_LENGTH, &result);
        napi_reject_deferred(env, command->receiver, result);
    }
    napi_delete_async_work(env, command->work);
}

template <size_t MaxBytes>
napi_value Execute(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    size_t size;
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc != 1 ||
        napi_get_value_string_utf8(env, args[0], nullptr, 0, &size) != napi_ok || size > MaxBytes) {
        napi_throw_type_error(env, nullptr, "鸿蒙遥控请求格式无效。");
        return nullptr;
    }
    auto command = std::make_unique<Command>();
    command->request.resize(size);
    napi_get_value_string_utf8(env, args[0], command->request.data(), size + 1, nullptr);

    napi_value promise;
    napi_value name;
    napi_create_promise(env, &command->receiver, &promise);
    napi_create_string_utf8(env, "HGhubRemote", NAPI_AUTO_LENGTH, &name);
    if (napi_create_async_work(env, nullptr, name, Work, Complete, command.get(), &command->work) != napi_ok ||
        napi_queue_async_work(env, command->work) != napi_ok) {
        if (command->work) napi_delete_async_work(env, command->work);
        napi_throw_error(env, nullptr, "无法安排鸿蒙遥控请求。");
        return nullptr;
    }
    command.release();
    return promise;
}

napi_value Init(napi_env env, napi_value exports) {
    napi_property_descriptor properties[] = {
        {"execute", nullptr, Execute<MaxRequestBytes>, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"prepareProxyImport", nullptr, Execute<MaxProxyImportBytes>, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"openSpeechModel", nullptr, OpenSpeechModel, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"openSpeechStream", nullptr, OpenSpeechStream, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"transcribe", nullptr, Transcribe, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(properties) / sizeof(properties[0]), properties);
    return exports;
}

napi_module module = {1, 0, nullptr, Init, "hghub_remote", nullptr, {nullptr}};
} // namespace

extern "C" __attribute__((constructor)) void RegisterHGhubRemote() {
    napi_module_register(&module);
}

# Kubernetes

- Helm charts: [PulseGW-Helm](https://github.com/keremzytn/PulseGW-Helm)
- Ingress controller: [PulseGW-Ingress](https://github.com/keremzytn/PulseGW-Ingress)

```bash
helm upgrade --install pulsegw charts/pulsegw -n pulsegw --create-namespace
helm upgrade --install pulsegw-ingress ../PulseGW-Ingress/charts/pulsegw-ingress \
  --set admin.url=http://pulsegw.pulsegw.svc:9180
```

Use `ingressClassName: pulsegw` on Ingress objects.
